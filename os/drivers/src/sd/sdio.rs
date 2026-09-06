//! The SDIO function protocol over any [`SdHost`]: enumeration (CMD5,
//! CMD3, CMD7, the CCCR and the CIS manufacturer tuple), CMD52 single
//! bytes and CMD53 byte- and block-mode moves. Host errors arrive here
//! already classified to [`BusError`]: above this point (the WiFi
//! stack is several layers) nothing needs the host's own vocabulary.

use thyra_hal::{to_bus_error, BlockError, BusError, SdDir, SdHost, SdResponse};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SdioError {
    Host(BusError),
    /// The card never signalled ready in the OCR handshake.
    NotReady,
    /// The card's R5 flags reported an error.
    CardStatus(u8),
    /// The CIS did not yield the tuple asked for.
    NoTuple,
}

/// A host error, classified.
pub fn from_host<E: BlockError>(e: E) -> SdioError {
    SdioError::Host(to_bus_error(e))
}

/// What SDIO enumeration learned about the card.
pub struct SdioCard {
    pub ocr: u32,
    pub functions: u32,
    pub rca: u16,
    pub cccr_rev: u8,
    pub vendor: u16,
    pub device: u16,
}

/// Bring an SDIO card from powered to selected and identified: CMD5
/// handshake, CMD3 address, CMD7 select, then CCCR and the manufacturer
/// tuple out of the CIS. The host is expected reset and at its
/// identification clock.
pub fn enumerate<H: SdHost>(host: &H) -> Result<SdioCard, SdioError> {
    // Probe the OCR, then accept it back until the card reports ready.
    // A fresh-out-of-reset card typically answers ready immediately.
    let ocr = host.command(5, 0, SdResponse::ShortNoCrc).map_err(from_host)?;
    let mut ready = ocr;
    let mut rounds = 100;
    while ready & 1 << 31 == 0 {
        rounds -= 1;
        if rounds == 0 {
            return Err(SdioError::NotReady);
        }
        ready = host.command(5, ocr & 0x00ff_8000, SdResponse::ShortNoCrc).map_err(from_host)?;
    }
    let functions = ready >> 28 & 0x7;

    let r6 = host.command(3, 0, SdResponse::Short).map_err(from_host)?;
    let rca = (r6 >> 16) as u16;
    host.command(7, (rca as u32) << 16, SdResponse::ShortBusy).map_err(from_host)?;

    let cccr_rev = io_rw_direct(host, 0, 0x00, None)?;
    // CIS pointer, little-endian 24 bits at CCCR 0x09..0x0b.
    let mut cis = 0u32;
    for (i, off) in [0x09u32, 0x0a, 0x0b].iter().enumerate() {
        cis |= (io_rw_direct(host, 0, *off, None)? as u32) << (8 * i);
    }
    // Walk the tuple chain for CISTPL_MANFID (0x20).
    let mut p = cis;
    for _ in 0..64 {
        let code = io_rw_direct(host, 0, p, None)?;
        if code == 0xff {
            break;
        }
        let link = io_rw_direct(host, 0, p + 1, None)?;
        if code == 0x20 && link >= 4 {
            let mut b = [0u8; 4];
            for (i, s) in b.iter_mut().enumerate() {
                *s = io_rw_direct(host, 0, p + 2 + i as u32, None)?;
            }
            return Ok(SdioCard {
                ocr: ready,
                functions,
                rca,
                cccr_rev,
                vendor: u16::from_le_bytes([b[0], b[1]]),
                device: u16::from_le_bytes([b[2], b[3]]),
            });
        }
        if link == 0xff {
            break;
        }
        p += 2 + link as u32;
    }
    Err(SdioError::NoTuple)
}

fn check_r5(r5: u32) -> Result<u8, SdioError> {
    let flags = (r5 >> 8) as u8;
    // Error flags: COM_CRC, ILLEGAL_CMD, general ERROR, FUNC/RFU.
    if flags & 0xcb != 0 {
        return Err(SdioError::CardStatus(flags));
    }
    Ok(r5 as u8)
}

/// CMD52: one byte, `write` stores `val`. R5 flags are checked.
pub fn io_rw_direct<H: SdHost>(host: &H, func: u32, addr: u32, write: Option<u8>) -> Result<u8, SdioError> {
    let mut arg = func << 28 | (addr & 0x1_ffff) << 9;
    if let Some(v) = write {
        arg |= 1 << 31 | v as u32;
    }
    check_r5(host.command(52, arg, SdResponse::Short).map_err(from_host)?)
}

/// CMD53 in byte mode, `buf.len()` bytes (a multiple of 4, at most
/// 512), incrementing address.
pub fn io_rw_extended<H: SdHost>(host: &H, func: u32, addr: u32, buf: &mut [u8], write: bool) -> Result<(), SdioError> {
    debug_assert!(buf.len() % 4 == 0 && buf.len() <= 512);
    let count = buf.len() as u32 & 0x1ff; // 512 encodes as 0
    let block_len = buf.len();
    cmd53(host, func, addr, buf, write, count, block_len)
}

/// CMD53 in block mode: `buf` is a whole number of `block_len` blocks
/// (the card side must have that block size programmed in its FBR),
/// incrementing address.
pub fn io_rw_blocks<H: SdHost>(
    host: &H,
    func: u32,
    addr: u32,
    buf: &mut [u8],
    write: bool,
    block_len: usize,
) -> Result<(), SdioError> {
    debug_assert!(block_len % 4 == 0 && block_len <= 512 && buf.len() % block_len == 0);
    let count = (buf.len() / block_len) as u32;
    cmd53(host, func, addr, buf, write, 1 << 27 | count, block_len)
}

fn cmd53<H: SdHost>(
    host: &H,
    func: u32,
    addr: u32,
    buf: &mut [u8],
    write: bool,
    count_field: u32,
    block_len: usize,
) -> Result<(), SdioError> {
    let mut arg = func << 28 | 1 << 26 | (addr & 0x1_ffff) << 9 | (count_field & 0x0800_01ff);
    if write {
        arg |= 1 << 31;
    }
    let dir = if write { SdDir::Write } else { SdDir::Read };
    let r5 = host.transfer(53, arg, dir, buf, block_len).map_err(from_host)?;
    check_r5(r5)?;
    Ok(())
}
