//! FlexSPI0 at 0x400C_8000 (header) driving a serial NOR flash through
//! IP commands: no memory mapping, no AHB buffers, just a command
//! engine and its FIFOs, which is all a block device needs.
//!
//! The block runs sequences out of a lookup table (`LUT`, +0x200, four
//! words per sequence, two instructions per word: opcode bits 15:10,
//! pad count 9:8, operand 7:0, and the same again in the high half;
//! NXP's `FLEXSPI_LUT_SEQ`). An IP command names a sequence and a
//! device address (`IPCR0`, `IPCR1` with the byte count and the
//! sequence index), fires with `IPCMD.TRG`, moves data through the IP
//! FIFOs (`TFDR`/`RFDR`, 32 words each, with a watermark and a push
//! or pop by writing the `IPTXWE`/`IPRXWA` interrupt flags), and ends
//! with `INTR.IPCMDDONE`, or `IPCMDERR` with a code in `STS1`. The
//! table is unlocked with the key 0x5AF05AF0 in `LUTKEY` and `LUTCR`
//! 2, locked again with 1. All from NXP's `fsl_flexspi.c`; the module
//! and flash configuration values are the FRDM example's for the
//! board's W25Q64JVSSIQ, sampling the read data through the loopback
//! from the DQS pad with one fixed delay cell (`DLLCR` 0x100).
//!
//! The functional clock is `FLEXSPICLKSEL` (SYSCON 0x4A8: 1 PLL0, 3
//! FRO_HF) through `FLEXSPICLKDIV` (0x4AC); FRO_HF undivided here, 48
//! MHz, well under the flash's quad rate.
//!
//! The W25Q64 sequences (its data sheet, and the example's table for
//! it): quad I/O read 0xEB with a 24-bit address on four pads, the
//! 0xF0 mode byte and four dummy cycles; page program 0x32 with the
//! address on one pad and the data on four; sector erase 0x20; write
//! enable 0x06; status registers 0x05 and 0x35 (bit 1 of the second
//! is QE, quad enable, factory-set on the "IQ" part); JEDEC id 0x9F;
//! and a plain 0x03 read on one pad as the reference for the quad one.

use core::cell::UnsafeCell;
use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{BlockDevice, BusError, Flash};

use super::syscon;

const FLEXSPI: usize = 0x400C_8000;
const MCR0: usize = FLEXSPI + 0x00;
const MCR1: usize = FLEXSPI + 0x04;
const MCR2: usize = FLEXSPI + 0x08;
const INTR: usize = FLEXSPI + 0x14;
const LUTKEY: usize = FLEXSPI + 0x18;
const LUTCR: usize = FLEXSPI + 0x1C;
const FLSHCR0: usize = FLEXSPI + 0x60;
const FLSHCR1: usize = FLEXSPI + 0x70;
const FLSHCR2: usize = FLEXSPI + 0x80;
const IPCR0: usize = FLEXSPI + 0xA0;
const IPCR1: usize = FLEXSPI + 0xA4;
const IPCMD: usize = FLEXSPI + 0xB0;
const IPRXFCR: usize = FLEXSPI + 0xB8;
const IPTXFCR: usize = FLEXSPI + 0xBC;
const DLLCR0: usize = FLEXSPI + 0xC0;
const STS0: usize = FLEXSPI + 0xE0;
const STS1: usize = FLEXSPI + 0xE4;
const IPRXFSTS: usize = FLEXSPI + 0xF0;
const RFDR: usize = FLEXSPI + 0x100;
const TFDR: usize = FLEXSPI + 0x180;
const LUT: usize = FLEXSPI + 0x200;

const MCR0_SWRESET: u32 = 1 << 0;
const MCR0_MDIS: u32 = 1 << 1;
const MCR0_RXCLKSRC_SHIFT: u32 = 4;
const RXCLKSRC_LOOPBACK_DQS: u32 = 1;
const MCR0_DOZEEN: u32 = 1 << 12;
const MCR0_COMBINATIONEN: u32 = 1 << 13;
const MCR0_IPGRANTWAIT_SHIFT: u32 = 16;
const MCR0_AHBGRANTWAIT_SHIFT: u32 = 24;
const MCR2_RESUMEWAIT_SHIFT: u32 = 24;
const INTR_IPCMDDONE: u32 = 1 << 0;
const INTR_IPCMDGE: u32 = 1 << 1;
const INTR_AHBCMDGE: u32 = 1 << 2;
const INTR_IPCMDERR: u32 = 1 << 3;
const INTR_AHBCMDERR: u32 = 1 << 4;
const INTR_IPRXWA: u32 = 1 << 5;
const INTR_IPTXWE: u32 = 1 << 6;
const INTR_SEQTIMEOUT: u32 = 1 << 11;
const LUT_KEY: u32 = 0x5AF0_5AF0;
const LUTCR_LOCK: u32 = 1;
const LUTCR_UNLOCK: u32 = 2;
const FLSHCR1_TCSH_SHIFT: u32 = 5;
const FLSHCR1_CSINTERVAL_SHIFT: u32 = 16;
const FLSHCR2_AWRSEQID_SHIFT: u32 = 8;
const IPCR1_ISEQID_SHIFT: u32 = 16;
const IPCMD_TRG: u32 = 1;
const IPRXFCR_CLR: u32 = 1;
/// `IPRXFCR[RXWMRK]`, bits 5:2: the receive watermark in 64-bit
/// entries, minus one. Zero means the CPU is asked to take eight bytes
/// at a time, which is what this driver did and what made reads slow.
const IPRXFCR_RXWMRK_SHIFT: u32 = 2;
/// Sixteen 64-bit entries, the whole 128-byte receive FIFO.
const RX_WATERMARK_ENTRIES: u32 = 16;
const RX_WATERMARK: usize = RX_WATERMARK_ENTRIES as usize * 8;
const IPTXFCR_CLR: u32 = 1;
const STS0_IDLE: u32 = 0x3;
const IPRXFSTS_FILL_MASK: u32 = 0xFF;
const DLLCR_ONE_CELL: u32 = 0x100;

// LUT instruction opcodes and pad codes (NXP's `fsl_flexspi.h`).
const CMD_STOP: u32 = 0x00;
const CMD_SDR: u32 = 0x01;
const CMD_RADDR_SDR: u32 = 0x02;
const CMD_MODE8_SDR: u32 = 0x07;
const CMD_WRITE_SDR: u32 = 0x08;
const CMD_READ_SDR: u32 = 0x09;
const CMD_DUMMY_SDR: u32 = 0x0C;
const PAD1: u32 = 0;
const PAD4: u32 = 2;

const fn instr(cmd: u32, pads: u32, operand: u32) -> u32 {
    (cmd << 10) | (pads << 8) | (operand & 0xFF)
}

const fn seq(a: u32, b: u32) -> u32 {
    a | (b << 16)
}

/// Sequence indices in the table below.
pub const SEQ_READ_QUAD: u32 = 0;
pub const SEQ_READ_STATUS: u32 = 1;
pub const SEQ_WRITE_ENABLE: u32 = 2;
pub const SEQ_READ_ID: u32 = 3;
pub const SEQ_ERASE_SECTOR: u32 = 5;
pub const SEQ_PAGE_PROGRAM: u32 = 7;
pub const SEQ_READ_STATUS2: u32 = 10;
pub const SEQ_READ_SINGLE: u32 = 11;
pub const SEQ_READ_UNIQUE_ID: u32 = 12;
const SEQUENCES: usize = 13;

/// The table, four words a sequence.
const fn table() -> [u32; SEQUENCES * 4] {
    let mut t = [0u32; SEQUENCES * 4];
    let r = (SEQ_READ_QUAD * 4) as usize;
    t[r] = seq(instr(CMD_SDR, PAD1, 0xEB), instr(CMD_RADDR_SDR, PAD4, 0x18));
    t[r + 1] = seq(
        instr(CMD_MODE8_SDR, PAD4, 0xF0),
        instr(CMD_DUMMY_SDR, PAD4, 0x04),
    );
    t[r + 2] = seq(instr(CMD_READ_SDR, PAD4, 0x00), instr(CMD_STOP, PAD1, 0));
    let s = (SEQ_READ_STATUS * 4) as usize;
    t[s] = seq(instr(CMD_SDR, PAD1, 0x05), instr(CMD_READ_SDR, PAD1, 0x00));
    let w = (SEQ_WRITE_ENABLE * 4) as usize;
    t[w] = seq(instr(CMD_SDR, PAD1, 0x06), instr(CMD_STOP, PAD1, 0));
    let i = (SEQ_READ_ID * 4) as usize;
    t[i] = seq(instr(CMD_SDR, PAD1, 0x9F), instr(CMD_READ_SDR, PAD1, 0x00));
    let e = (SEQ_ERASE_SECTOR * 4) as usize;
    t[e] = seq(instr(CMD_SDR, PAD1, 0x20), instr(CMD_RADDR_SDR, PAD1, 0x18));
    let p = (SEQ_PAGE_PROGRAM * 4) as usize;
    t[p] = seq(instr(CMD_SDR, PAD1, 0x32), instr(CMD_RADDR_SDR, PAD1, 0x18));
    t[p + 1] = seq(instr(CMD_WRITE_SDR, PAD4, 0x00), instr(CMD_STOP, PAD1, 0));
    let s2 = (SEQ_READ_STATUS2 * 4) as usize;
    t[s2] = seq(instr(CMD_SDR, PAD1, 0x35), instr(CMD_READ_SDR, PAD1, 0x00));
    let rs = (SEQ_READ_SINGLE * 4) as usize;
    t[rs] = seq(instr(CMD_SDR, PAD1, 0x03), instr(CMD_RADDR_SDR, PAD1, 0x18));
    t[rs + 1] = seq(instr(CMD_READ_SDR, PAD1, 0x00), instr(CMD_STOP, PAD1, 0));
    let u = (SEQ_READ_UNIQUE_ID * 4) as usize;
    // 0x4B: the command, then four dummy bytes, then the eight-byte
    // factory serial. All single-pad, so the dummy is 32 clocks.
    t[u] = seq(instr(CMD_SDR, PAD1, 0x4B), instr(CMD_DUMMY_SDR, PAD1, 0x20));
    t[u + 1] = seq(instr(CMD_READ_SDR, PAD1, 0x00), instr(CMD_STOP, PAD1, 0));
    t
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// `IPCMDERR`, with `STS1`'s error code.
    Command(u32),
    Timeout,
    Busy,
}

fn reg(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}

fn set(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

fn spin(ok: impl Fn() -> bool) -> bool {
    for _ in 0..4_000_000u32 {
        if ok() {
            return true;
        }
    }
    false
}

fn idle() -> bool {
    reg(STS0) & STS0_IDLE == STS0_IDLE
}

/// The flash size the controller is told, in KiB.
pub const FLASH_KIB: u32 = 8192;
pub const PAGE: usize = 256;
pub const SECTOR: usize = 4096;

/// Bring the controller up for the board's flash on port A1 and load
/// the sequence table. The caller has routed the pins.
pub fn init() -> Result<(), Error> {
    syscon::enable(syscon::FLEXSPI);
    syscon::flexspi_clock(1);
    // NXP's `FLEXSPI_Init`: the module disabled while configured.
    set(MCR0, reg(MCR0) & !MCR0_MDIS);
    set(
        MCR0,
        (RXCLKSRC_LOOPBACK_DQS << MCR0_RXCLKSRC_SHIFT)
            | MCR0_DOZEEN
            | MCR0_COMBINATIONEN
            | (0xFF << MCR0_IPGRANTWAIT_SHIFT)
            | (0xFF << MCR0_AHBGRANTWAIT_SHIFT)
            | MCR0_MDIS,
    );
    set(MCR1, (0xFFFF << 16) | 0xFFFF);
    set(
        MCR2,
        (reg(MCR2) & !(0xFF << MCR2_RESUMEWAIT_SHIFT)) | (0x20 << MCR2_RESUMEWAIT_SHIFT),
    );
    // Watermarks of eight bytes (field value plus one, in 8-byte units).
    set(IPRXFCR, (RX_WATERMARK_ENTRIES - 1) << IPRXFCR_RXWMRK_SHIFT);
    set(IPTXFCR, 0);
    set(MCR0, reg(MCR0) & !MCR0_MDIS);
    if !spin(idle) {
        return Err(Error::Busy);
    }
    // `FLEXSPI_SetFlashConfig` for port A1: size, chip-select timing
    // (setup and hold 3 cycles, interval 2), the AHB sequences named
    // even though nothing here reads through the AHB, and the DLL.
    set(FLSHCR0, FLASH_KIB);
    set(
        FLSHCR1,
        3 | (3 << FLSHCR1_TCSH_SHIFT) | (2 << FLSHCR1_CSINTERVAL_SHIFT),
    );
    set(FLSHCR2, (9 << FLSHCR2_AWRSEQID_SHIFT) | SEQ_READ_QUAD);
    set(DLLCR0, DLLCR_ONE_CELL);
    set(MCR0, reg(MCR0) | MCR0_MDIS);
    set(MCR0, reg(MCR0) & !MCR0_MDIS);
    if !spin(idle) {
        return Err(Error::Busy);
    }
    // The table.
    set(LUTKEY, LUT_KEY);
    set(LUTCR, LUTCR_UNLOCK);
    for (i, w) in table().iter().enumerate() {
        set(LUT + i * 4, *w);
    }
    set(LUTKEY, LUT_KEY);
    set(LUTCR, LUTCR_LOCK);
    // A software reset, as NXP does after the table.
    set(MCR0, reg(MCR0) | MCR0_SWRESET);
    if !spin(|| reg(MCR0) & MCR0_SWRESET == 0) {
        return Err(Error::Busy);
    }
    Ok(())
}

fn begin(seq_index: u32, addr: u32, bytes: usize) -> Result<(), Error> {
    if !spin(idle) {
        return Err(Error::Busy);
    }
    set(
        INTR,
        INTR_AHBCMDERR
            | INTR_IPCMDERR
            | INTR_AHBCMDGE
            | INTR_IPCMDGE
            | INTR_IPCMDDONE
            | INTR_SEQTIMEOUT,
    );
    set(IPCR0, addr);
    set(IPTXFCR, reg(IPTXFCR) | IPTXFCR_CLR);
    set(IPRXFCR, reg(IPRXFCR) | IPRXFCR_CLR);
    set(
        IPCR1,
        (bytes as u32 & 0xFFFF) | (seq_index << IPCR1_ISEQID_SHIFT),
    );
    set(IPCMD, IPCMD_TRG);
    Ok(())
}

fn finish() -> Result<(), Error> {
    if !spin(|| reg(INTR) & (INTR_IPCMDDONE | INTR_IPCMDERR | INTR_SEQTIMEOUT) != 0) {
        return Err(Error::Timeout);
    }
    let intr = reg(INTR);
    if intr & (INTR_IPCMDERR | INTR_SEQTIMEOUT) != 0 {
        let code = (reg(STS1) >> 24) & 0xF;
        set(INTR, INTR_IPCMDERR | INTR_SEQTIMEOUT);
        return Err(Error::Command(code));
    }
    set(INTR, INTR_IPCMDDONE);
    Ok(())
}

/// A sequence with no data.
pub fn command(seq_index: u32, addr: u32) -> Result<(), Error> {
    begin(seq_index, addr, 0)?;
    finish()
}

/// A sequence that reads `buf.len()` bytes from the device.
///
/// Drained a watermark at a time. Each acknowledgement is a round trip
/// the controller waits on, so taking eight bytes per trip (the reset
/// value) spends nearly all of a read on handshaking: MEASURED at 272
/// KB/s before this, on a quad NOR clocked from a 48 MHz root.
pub fn read(seq_index: u32, addr: u32, buf: &mut [u8]) -> Result<(), Error> {
    begin(seq_index, addr, buf.len())?;
    let mut done = 0usize;
    while done < buf.len() {
        // A full watermark, or at the tail whatever is left: the
        // controller raises the watermark flag for the first and fills
        // the FIFO for the second, so wait for either.
        let left = buf.len() - done;
        let want = RX_WATERMARK.min(left);
        if !spin(|| {
            reg(INTR) & INTR_IPRXWA != 0
                || (reg(IPRXFSTS) & IPRXFSTS_FILL_MASK) as usize * 8 >= want
        }) {
            return Err(Error::Timeout);
        }
        // Staged a word at a time and copied once. Writing each byte
        // into the caller's buffer individually costs a bounds check
        // and a counter update per byte, which an optimised build
        // removes and an unoptimised one does not: MEASURED at 300
        // KB/s unoptimised against 8.8 MB/s optimised, on the same
        // hardware, with single-lane and quad reads coming back at the
        // same speed because neither was near the bus.
        //
        // Every board on a bench runs unoptimised, so the loop should
        // not need the optimiser to be reasonable.
        let mut stage = [0u32; RX_WATERMARK / 4];
        for (i, w) in stage.iter_mut().take(want.div_ceil(4)).enumerate() {
            *w = reg(RFDR + i * 4);
        }
        // SAFETY: `stage` is `want.div_ceil(4)` words of initialised
        // storage, and `want` bytes is inside it. Every target this
        // runs on is little-endian, which is the order the FIFO's
        // words carry and the order the flash sent them in.
        let bytes = unsafe { core::slice::from_raw_parts(stage.as_ptr() as *const u8, want) };
        buf[done..done + want].copy_from_slice(bytes);
        done += want;
        set(INTR, INTR_IPRXWA);
    }
    finish()
}

/// A sequence that writes `data` to the device.
pub fn write(seq_index: u32, addr: u32, data: &[u8]) -> Result<(), Error> {
    begin(seq_index, addr, data.len())?;
    let mut done = 0usize;
    while done < data.len() {
        if !spin(|| reg(INTR) & INTR_IPTXWE != 0) {
            return Err(Error::Timeout);
        }
        for i in 0..2 {
            let mut word = [0u8; 4];
            for b in word.iter_mut() {
                if done < data.len() {
                    *b = data[done];
                    done += 1;
                }
            }
            set(TFDR + i * 4, u32::from_le_bytes(word));
        }
        set(INTR, INTR_IPTXWE);
    }
    finish()
}

/// The JEDEC id: manufacturer, memory type, capacity.
pub fn jedec_id() -> Result<[u8; 3], Error> {
    let mut id = [0u8; 3];
    read(SEQ_READ_ID, 0, &mut id)?;
    Ok(id)
}

/// The flash chip's 64-bit factory serial (`0x4B`). Every W25Q part
/// leaves the factory with a different one, which makes it the only
/// number on this board that is this board's alone: the MCXN947 itself
/// has no die serial to read.
pub fn unique_id() -> Result<[u8; 8], Error> {
    let mut id = [0u8; 8];
    read(SEQ_READ_UNIQUE_ID, 0, &mut id)?;
    Ok(id)
}

/// Status register 1 (bit 0 busy, bit 1 write-enable latch).
pub fn status() -> Result<u8, Error> {
    let mut s = [0u8; 1];
    read(SEQ_READ_STATUS, 0, &mut s)?;
    Ok(s[0])
}

/// Status register 2 (bit 1 QE).
pub fn status2() -> Result<u8, Error> {
    let mut s = [0u8; 1];
    read(SEQ_READ_STATUS2, 0, &mut s)?;
    Ok(s[0])
}

fn wait_ready() -> Result<(), Error> {
    for _ in 0..200_000u32 {
        if status()? & 1 == 0 {
            return Ok(());
        }
    }
    Err(Error::Timeout)
}

/// Erase the 4 KiB sector holding `addr`.
pub fn erase_sector(addr: u32) -> Result<(), Error> {
    command(SEQ_WRITE_ENABLE, 0)?;
    command(SEQ_ERASE_SECTOR, addr)?;
    wait_ready()
}

/// Program up to a page at `addr`, within one page.
pub fn program_page(addr: u32, data: &[u8]) -> Result<(), Error> {
    if data.is_empty() || data.len() > PAGE || (addr as usize % PAGE) + data.len() > PAGE {
        return Err(Error::Command(0xF));
    }
    command(SEQ_WRITE_ENABLE, 0)?;
    write(SEQ_PAGE_PROGRAM, addr, data)?;
    wait_ready()
}

/// Read `buf.len()` bytes at `addr` through the quad I/O sequence.
pub fn read_quad(addr: u32, buf: &mut [u8]) -> Result<(), Error> {
    read(SEQ_READ_QUAD, addr, buf)
}

/// Read `buf.len()` bytes at `addr` on one data line.
pub fn read_single(addr: u32, buf: &mut [u8]) -> Result<(), Error> {
    read(SEQ_READ_SINGLE, addr, buf)
}

// ---- the flash as a device -------------------------------------------------

impl From<Error> for BusError {
    fn from(e: Error) -> Self {
        match e {
            Error::Timeout => BusError::Timeout,
            Error::Command(_) | Error::Busy => BusError::Bus,
        }
    }
}

/// One sector of RAM for [`QspiNor`]'s rewrite path, declared as a
/// `static` by the board rather than materialised on a task stack
/// (see `spinor::Scratch` for the fault that rule came from).
pub struct Scratch(UnsafeCell<[u8; SECTOR]>);

// SAFETY: a `Scratch` is only reached through the one `QspiNor` built
// over it, and that lives behind a single lock (the device registry's
// handle), so no two paths touch the buffer at once.
unsafe impl Sync for Scratch {}

impl Scratch {
    pub const fn new() -> Self {
        Self(UnsafeCell::new([0; SECTOR]))
    }
}

/// The board's QSPI flash behind the controller, as 512-byte blocks
/// for FAT and as erase sectors for a flash filesystem. There is one
/// controller and one chip, so the state is the controller's; this
/// type exists to carry the scratch sector and the trait impls.
pub struct QspiNor {
    scratch: &'static Scratch,
}

impl QspiNor {
    pub const fn new(scratch: &'static Scratch) -> Self {
        Self { scratch }
    }

    pub const fn size() -> usize {
        FLASH_KIB as usize * 1024
    }
}

impl BlockDevice for QspiNor {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError> {
        let addr = lba as usize * 512;
        if addr + 512 > Self::size() {
            return Err(BusError::Bus);
        }
        Ok(read_quad(addr as u32, buf)?)
    }

    /// Same three speeds as the SPI NOR layer: identical data is a
    /// no-op, data reachable by clearing bits is programmed in place,
    /// and only a true rewrite pays for the sector read-erase-program.
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError> {
        let addr = lba as usize * 512;
        if addr + 512 > Self::size() {
            return Err(BusError::Bus);
        }
        let mut old = [0u8; 512];
        read_quad(addr as u32, &mut old)?;
        if old == *buf {
            return Ok(());
        }
        if old.iter().zip(buf).all(|(o, n)| o & n == *n) {
            for page in 0..512 / PAGE {
                program_page(
                    (addr + page * PAGE) as u32,
                    &buf[page * PAGE..(page + 1) * PAGE],
                )?;
            }
            return Ok(());
        }
        // SAFETY: exclusive by construction (see `Scratch`); `&mut self`
        // proves no other borrow of this QspiNor is live.
        let scratch = unsafe { &mut *self.scratch.0.get() };
        let base = addr & !(SECTOR - 1);
        let off = addr - base;
        read_quad(base as u32, scratch)?;
        scratch[off..off + 512].copy_from_slice(buf);
        erase_sector(base as u32)?;
        for page in 0..SECTOR / PAGE {
            program_page(
                (base + page * PAGE) as u32,
                &scratch[page * PAGE..(page + 1) * PAGE],
            )?;
        }
        Ok(())
    }

    fn blocks(&mut self) -> u32 {
        (Self::size() / 512) as u32
    }
}

impl Flash for QspiNor {
    fn block_size(&self) -> u32 {
        SECTOR as u32
    }

    fn block_count(&self) -> u32 {
        (Self::size() / SECTOR) as u32
    }

    fn read(&mut self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), BusError> {
        let addr = block as usize * SECTOR + off as usize;
        if addr + buf.len() > Self::size() {
            return Err(BusError::Bus);
        }
        Ok(read_quad(addr as u32, buf)?)
    }

    /// Page programs, split at page boundaries, so a caller may write
    /// any byte range inside the sector.
    fn program(&mut self, block: u32, off: u32, data: &[u8]) -> Result<(), BusError> {
        let mut addr = block as usize * SECTOR + off as usize;
        if off as usize + data.len() > SECTOR || addr + data.len() > Self::size() {
            return Err(BusError::Bus);
        }
        let mut rest = data;
        while !rest.is_empty() {
            let room = PAGE - addr % PAGE;
            let n = rest.len().min(room);
            program_page(addr as u32, &rest[..n])?;
            addr += n;
            rest = &rest[n..];
        }
        Ok(())
    }

    fn erase(&mut self, block: u32) -> Result<(), BusError> {
        let addr = block as usize * SECTOR;
        if addr >= Self::size() {
            return Err(BusError::Bus);
        }
        Ok(erase_sector(addr as u32)?)
    }
}
