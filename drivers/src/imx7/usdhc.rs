//! i.MX7D uSDHC host controller, driven for SDIO (the AP6335 WiFi
//! module on the Pico-Pi's uSDHC2).
//!
//! The uSDHC is NXP's take on SDHCI: same concepts, shuffled
//! registers (the transfer-mode half of SDHCI's command register
//! lives in MIX_CTRL, clocking in SYS_CTRL is prescaler * divisor
//! rather than one field). Everything here is PIO through the data
//! buffer port; the WiFi control path moves tens of bytes and the
//! firmware download tops out around half a megabyte per boot, which
//! PIO at 25 MHz handles in well under a second. DMA can join when a
//! throughput number demands it.
//!
//! The card side implements just enough of the SDIO spec to enumerate
//! a function and move bytes: CMD5 (IO_SEND_OP_COND), CMD3/CMD7
//! (address and select), CMD52 (IO_RW_DIRECT) and byte-mode CMD53
//! (IO_RW_EXTENDED). Verified against the SD Physical/SDIO simplified
//! specifications and the i.MX7D reference manual register tables.

use core::ptr::{read_volatile, write_volatile};

// Register offsets (RM 10.3.7).
const BLK_ATT: usize = 0x04;
const CMD_ARG: usize = 0x08;
const CMD_XFR_TYP: usize = 0x0c;
const CMD_RSP0: usize = 0x10;
const DATA_BUFF: usize = 0x20;
const PRES_STATE: usize = 0x24;
const PROT_CTRL: usize = 0x28;
const SYS_CTRL: usize = 0x2c;
const INT_STATUS: usize = 0x30;
const INT_STATUS_EN: usize = 0x34;
const WTMK_LVL: usize = 0x44;
const MIX_CTRL: usize = 0x48;

// PRES_STATE bits.
const CIHB: u32 = 1 << 0; // command line busy
const CDIHB: u32 = 1 << 1; // data lines busy
const SDSTB: u32 = 1 << 3; // clock stable
const BWEN: u32 = 1 << 10; // write buffer ready
const BREN: u32 = 1 << 11; // read buffer ready

// SYS_CTRL bits.
const INITA: u32 = 1 << 27; // send 80 init clocks, self-clearing
const RSTA: u32 = 1 << 24; // reset the whole host

// INT_STATUS bits (W1C).
const CC: u32 = 1 << 0; // command complete
const TC: u32 = 1 << 1; // transfer complete
const BWR: u32 = 1 << 4;
const BRR: u32 = 1 << 5;
const CTOE: u32 = 1 << 16; // command timeout
const CMD_ERRS: u32 = 0xf << 16; // timeout, CRC, end bit, index
const DATA_ERRS: u32 = 0x7 << 20; // data timeout, CRC, end bit

// MIX_CTRL bits.
const DTDSEL: u32 = 1 << 4; // 1 = card-to-host

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SdError {
    /// Command got no response (absent or unpowered card).
    CmdTimeout,
    /// Response or data arrived broken (CRC, end bit, index).
    Signal,
    DataTimeout,
    /// The card's R5 flags reported an error.
    CardStatus(u8),
    /// Enumeration gave up (OCR never signalled ready).
    NotReady,
    /// The CIS did not yield the tuple asked for.
    NoTuple,
}

/// Response shapes the uSDHC distinguishes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rsp {
    /// 48-bit with CRC and index check (R1, R5, R6).
    Checked,
    /// 48-bit, CRC and index ignored (R4: its CRC field is all-ones).
    Loose,
    /// 48-bit with busy (R1b).
    CheckedBusy,
}

/// One CMD53 data phase: `buf` split into `block_len`-byte blocks
/// (byte mode is simply a single block).
struct Xfer<'a> {
    read: bool,
    buf: &'a mut [u8],
    block_len: usize,
}

pub struct Usdhc {
    base: usize,
}

impl Usdhc {
    /// # Safety
    /// `base` must be a uSDHC instance's MMIO base, mapped as device
    /// memory, its clocks gated on, with this the only driver.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn w(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    fn spin(&self, off: usize, mask: u32, set: bool, mut tries: u32) -> Result<(), SdError> {
        loop {
            let hit = self.r(off) & mask;
            if (set && hit == mask) || (!set && hit == 0) {
                return Ok(());
            }
            tries -= 1;
            if tries == 0 {
                return Err(SdError::CmdTimeout);
            }
            core::hint::spin_loop();
        }
    }

    /// Reset the host and leave it at the identification clock
    /// (about 400 kHz) on a 1-bit bus, 80 init clocks sent.
    pub fn init(&self) -> Result<(), SdError> {
        self.w(SYS_CTRL, self.r(SYS_CTRL) | RSTA);
        self.spin(SYS_CTRL, RSTA, false, 1_000_000)?;
        // Little-endian data port; reset default, but the boot ROM may
        // have been here before us.
        let prot = (self.r(PROT_CTRL) & !(0x3 << 4 | 0x3 << 1)) | 0x2 << 4;
        self.w(PROT_CTRL, prot);
        // Max data timeout, identification clock: 196.36 MHz base,
        // prescaler 256, divisor 2: 383 kHz.
        self.set_clock(0x80, 1);
        // Surface every completion and error in INT_STATUS; nothing is
        // signalled as an interrupt (the driver polls).
        self.w(INT_STATUS_EN, 0x1173_00ff);
        self.w(SYS_CTRL, self.r(SYS_CTRL) | INITA);
        self.spin(SYS_CTRL, INITA, false, 1_000_000)?;
        Ok(())
    }

    /// Program SDCLKFS (power-of-two prescaler byte) and DVS (divide
    /// by n+1), waiting for the divider to report stable.
    fn set_clock(&self, prescaler: u32, dvs: u32) {
        let _ = self.spin(PRES_STATE, SDSTB, true, 1_000_000);
        let mut sc = self.r(SYS_CTRL);
        sc &= !(0xff << 8 | 0xf << 4 | 0xf << 16);
        sc |= prescaler << 8 | dvs << 4 | 0xe << 16; // DTOCV: longest
        self.w(SYS_CTRL, sc);
        let _ = self.spin(PRES_STATE, SDSTB, true, 1_000_000);
    }

    /// Full-speed operation once the card is enumerated: 24.5 MHz
    /// (196.36 MHz / 8), safely inside every card's 25 MHz.
    pub fn clock_full_speed(&self) {
        self.set_clock(0x02, 1);
    }

    /// 4-bit bus (the card side is switched via CCCR separately).
    pub fn bus_width_4(&self) {
        self.w(PROT_CTRL, (self.r(PROT_CTRL) & !(0x3 << 1)) | 0x1 << 1);
    }

    fn command(&self, index: u32, arg: u32, rsp: Rsp, data: Option<Xfer>) -> Result<u32, SdError> {
        self.spin(PRES_STATE, CIHB | CDIHB, false, 1_000_000)?;
        self.w(INT_STATUS, 0xffff_ffff);
        self.w(CMD_ARG, arg);

        let mut xfr = index << 24;
        xfr |= match rsp {
            Rsp::Loose => 0x2 << 16,
            Rsp::Checked => 0x2 << 16 | 1 << 19 | 1 << 20,
            Rsp::CheckedBusy => 0x3 << 16 | 1 << 19 | 1 << 20,
        };
        if let Some(x) = &data {
            let blk = x.block_len as u32;
            let count = (x.buf.len() / x.block_len) as u32;
            debug_assert!(blk % 4 == 0 && blk <= 512 && x.buf.len() % x.block_len == 0);
            self.w(BLK_ATT, count << 16 | blk);
            // Watermark in words: one block per buffer-ready burst.
            let wml = (blk / 4).max(1);
            self.w(WTMK_LVL, wml << 16 | wml);
            let mut mix = if x.read { DTDSEL } else { 0 };
            if count > 1 {
                mix |= 1 << 1 | 1 << 5; // BCEN | MSBSEL: multi-block
            }
            self.w(MIX_CTRL, mix);
            xfr |= 1 << 21; // DPSEL
        }
        self.w(CMD_XFR_TYP, xfr);

        // Command phase.
        let mut tries = 5_000_000u32;
        loop {
            let st = self.r(INT_STATUS);
            if st & CMD_ERRS != 0 {
                self.w(INT_STATUS, CMD_ERRS | CC);
                self.reset_lines();
                return Err(if st & CTOE != 0 { SdError::CmdTimeout } else { SdError::Signal });
            }
            if st & CC != 0 {
                break;
            }
            tries -= 1;
            if tries == 0 {
                return Err(SdError::CmdTimeout);
            }
        }

        // Data phase, PIO through the 32-bit buffer port: wait for the
        // buffer-ready flag once per block, then move one block.
        if let Some(x) = data {
            let ready = if x.read { BRR } else { BWR };
            for block in x.buf.chunks_mut(x.block_len) {
                let mut tries = 50_000_000u32;
                loop {
                    let st = self.r(INT_STATUS);
                    if st & DATA_ERRS != 0 {
                        self.w(INT_STATUS, DATA_ERRS | TC);
                        self.reset_lines();
                        return Err(SdError::DataTimeout);
                    }
                    if st & ready != 0 {
                        self.w(INT_STATUS, ready);
                        break;
                    }
                    tries -= 1;
                    if tries == 0 {
                        return Err(SdError::DataTimeout);
                    }
                }
                for i in 0..block.len() / 4 {
                    if x.read {
                        let v = self.r(DATA_BUFF);
                        block[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
                    } else {
                        let mut b = [0u8; 4];
                        b.copy_from_slice(&block[i * 4..i * 4 + 4]);
                        self.w(DATA_BUFF, u32::from_le_bytes(b));
                    }
                }
            }
            self.spin(INT_STATUS, TC, true, 5_000_000)
                .map_err(|_| SdError::DataTimeout)?;
        }

        Ok(self.r(CMD_RSP0))
    }

    /// Clear a failed command or data phase without a full re-init.
    fn reset_lines(&self) {
        self.w(SYS_CTRL, self.r(SYS_CTRL) | 1 << 25 | 1 << 26); // RSTC | RSTD
        let _ = self.spin(SYS_CTRL, 1 << 25 | 1 << 26, false, 1_000_000);
    }

    // ---- SDIO protocol ------------------------------------------------

    /// CMD52: one byte, `write` stores `val`. R5 flags are checked.
    pub fn io_rw_direct(&self, func: u32, addr: u32, write: Option<u8>) -> Result<u8, SdError> {
        let mut arg = func << 28 | (addr & 0x1_ffff) << 9;
        if let Some(v) = write {
            arg |= 1 << 31 | v as u32;
        }
        let r5 = self.command(52, arg, Rsp::Checked, None)?;
        let flags = (r5 >> 8) as u8;
        // Error flags: COM_CRC, ILLEGAL_CMD, general ERROR, FUNC/RFU.
        if flags & 0xcb != 0 {
            return Err(SdError::CardStatus(flags));
        }
        Ok(r5 as u8)
    }

    /// CMD53 in byte mode, `buf.len()` bytes (multiple of 4, at most
    /// 512), incrementing address.
    pub fn io_rw_extended(
        &self,
        func: u32,
        addr: u32,
        buf: &mut [u8],
        write: bool,
    ) -> Result<(), SdError> {
        debug_assert!(buf.len() % 4 == 0 && buf.len() <= 512);
        let count = buf.len() as u32 & 0x1ff; // 512 encodes as 0
        let block_len = buf.len();
        self.cmd53(func, addr, buf, write, count, block_len)
    }

    /// CMD53 in block mode: `buf` is a whole number of `block_len`
    /// blocks (the card side must have that block size programmed in
    /// its FBR), incrementing address.
    pub fn io_rw_blocks(
        &self,
        func: u32,
        addr: u32,
        buf: &mut [u8],
        write: bool,
        block_len: usize,
    ) -> Result<(), SdError> {
        debug_assert!(block_len % 4 == 0 && block_len <= 512 && buf.len() % block_len == 0);
        let count = (buf.len() / block_len) as u32;
        self.cmd53(func, addr, buf, write, 1 << 27 | count, block_len)
    }

    fn cmd53(
        &self,
        func: u32,
        addr: u32,
        buf: &mut [u8],
        write: bool,
        count_field: u32,
        block_len: usize,
    ) -> Result<(), SdError> {
        let mut arg = func << 28 | 1 << 26 | (addr & 0x1_ffff) << 9 | (count_field & 0x0800_01ff);
        if write {
            arg |= 1 << 31;
        }
        let read = !write;
        let r5 = self.command(53, arg, Rsp::Checked, Some(Xfer { read, buf, block_len }))?;
        let flags = (r5 >> 8) as u8;
        if flags & 0xcb != 0 {
            return Err(SdError::CardStatus(flags));
        }
        Ok(())
    }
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

/// Bring an SDIO card from powered to selected and identified:
/// CMD5 handshake, CMD3 address, CMD7 select, then CCCR and the
/// manufacturer tuple out of the CIS.
pub fn enumerate(host: &Usdhc) -> Result<SdioCard, SdError> {
    // Probe the OCR, then accept it back until the card reports ready.
    // A fresh-out-of-reset card typically answers ready immediately.
    let ocr = host.command(5, 0, Rsp::Loose, None)?;
    let mut ready = ocr;
    let mut rounds = 100;
    while ready & 1 << 31 == 0 {
        rounds -= 1;
        if rounds == 0 {
            return Err(SdError::NotReady);
        }
        ready = host.command(5, ocr & 0x00ff_8000, Rsp::Loose, None)?;
    }
    let functions = ready >> 28 & 0x7;

    let r6 = host.command(3, 0, Rsp::Checked, None)?;
    let rca = (r6 >> 16) as u16;
    host.command(7, (rca as u32) << 16, Rsp::CheckedBusy, None)?;

    let cccr_rev = host.io_rw_direct(0, 0x00, None)?;
    // CIS pointer, little-endian 24 bits at CCCR 0x09..0x0b.
    let mut cis = 0u32;
    for (i, off) in [0x09u32, 0x0a, 0x0b].iter().enumerate() {
        cis |= (host.io_rw_direct(0, *off, None)? as u32) << (8 * i);
    }

    // Walk the tuple chain for CISTPL_MANFID (0x20).
    let mut p = cis;
    for _ in 0..64 {
        let code = host.io_rw_direct(0, p, None)?;
        if code == 0xff {
            break;
        }
        let link = host.io_rw_direct(0, p + 1, None)?;
        if code == 0x20 && link >= 4 {
            let mut b = [0u8; 4];
            for (i, s) in b.iter_mut().enumerate() {
                *s = host.io_rw_direct(0, p + 2 + i as u32, None)?;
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
    Err(SdError::NoTuple)
}
