//! I2C master (H7 I2C IP), 7-bit addressing, polling with timeouts.
//!
//! `TIMINGR` encodes the bus timing for a given kernel clock; use
//! [`timing_100khz_at_100mhz`] with the standard post-boot clock tree, or
//! supply your own (CubeMX computes them) for other rates.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::dt::MmioNode;
use thyra_hal::{BusError, I2cBus};

const CR1: usize = 0x00;
const CR2: usize = 0x04;
const TIMINGR: usize = 0x10;
const ISR: usize = 0x18;
const ICR: usize = 0x1C;
const RXDR: usize = 0x24;
const TXDR: usize = 0x28;

const CR1_PE: u32 = 1;
const CR2_RD_WRN: u32 = 1 << 10;
const CR2_START: u32 = 1 << 13;
const CR2_AUTOEND: u32 = 1 << 25;
const ISR_TXIS: u32 = 1 << 1;
const ISR_RXNE: u32 = 1 << 2;
const ISR_NACKF: u32 = 1 << 4;
const ISR_STOPF: u32 = 1 << 5;
const ISR_BUSY: u32 = 1 << 15;

/// 100 kHz standard mode from a 100 MHz kernel clock (PRESC=9 → 10 MHz,
/// SCLL/SCLH ≈ 47/40, data setup/hold per RM0399 example table).
pub const fn timing_100khz_at_100mhz() -> u32 {
    (9 << 28) | (0x13 << 20) | (0x2 << 16) | (0x28 << 8) | 0x2F
}

pub struct I2c {
    base: usize,
}

impl I2c {
    /// The caller routes SCL/SDA pins (open-drain, AF) and enables the
    /// peripheral clock before constructing.
    pub fn new(node: &MmioNode, timingr: u32) -> I2c {
        let base = node.base;
        unsafe {
            write_volatile((base + CR1) as *mut u32, 0);
            write_volatile((base + TIMINGR) as *mut u32, timingr);
            write_volatile((base + CR1) as *mut u32, CR1_PE);
        }
        I2c { base }
    }

    /// Wait for `flag` or a NACK. It does NOT clear anything: flag
    /// housekeeping belongs to [`I2c::finish`], after STOP completes.
    fn wait(&self, flag: u32) -> Result<(), BusError> {
        for _ in 0..1_000_000 {
            let isr = unsafe { read_volatile((self.base + ISR) as *const u32) };
            if isr & ISR_NACKF != 0 {
                return Err(BusError::Nack);
            }
            if isr & flag != 0 {
                return Ok(());
            }
        }
        Err(BusError::Timeout)
    }

    /// End of transaction: wait for the STOP to actually complete, THEN
    /// sample NACK and clear the sticky flags. Clearing before the STOP
    /// lands leaves a stale STOPF that makes the next transfer lie.
    fn finish(&self) -> Result<(), BusError> {
        let mut stopped = false;
        for _ in 0..1_000_000 {
            if unsafe { read_volatile((self.base + ISR) as *const u32) } & ISR_STOPF != 0 {
                stopped = true;
                break;
            }
        }
        let nacked =
            unsafe { read_volatile((self.base + ISR) as *const u32) } & ISR_NACKF != 0;
        unsafe { write_volatile((self.base + ICR) as *mut u32, ISR_NACKF | ISR_STOPF) };
        if !stopped {
            Err(BusError::Timeout)
        } else if nacked {
            Err(BusError::Nack)
        } else {
            Ok(())
        }
    }

    fn start(&self, addr: u8, len: usize, read: bool, autoend: bool) {
        // A START issued while the previous STOP is still completing makes
        // the next transaction inherit stale flags (the ghost-ACK bug).
        for _ in 0..1_000_000 {
            if unsafe { read_volatile((self.base + ISR) as *const u32) } & ISR_BUSY == 0 {
                break;
            }
        }
        self.start_raw(addr, len, read, autoend);
    }

    /// Issue START without the not-BUSY gate. This is the ONLY correct
    /// start for the second phase of a repeated-start transfer: BUSY
    /// stays set from the first phase until a STOP by design, so
    /// gating on it there is not caution, it is a full 1M-iteration
    /// spin (half a second of CPU) before every register read. Found
    /// by the GUI demo's frame profiler, paid invisibly by every
    /// `write_read` before it.
    fn start_raw(&self, addr: u8, len: usize, read: bool, autoend: bool) {
        let mut cr2 = ((addr as u32) << 1) | ((len as u32) << 16) | CR2_START;
        if read {
            cr2 |= CR2_RD_WRN;
        }
        if autoend {
            cr2 |= CR2_AUTOEND;
        }
        unsafe { write_volatile((self.base + CR2) as *mut u32, cr2) };
    }
}

/// NBYTES is one byte in CR2; a longer transfer would set the RELOAD
/// bit and silently corrupt the setup. This driver has no reload
/// state machine, so it rejects rather than misbehave (the ft5336,
/// its only user, moves 4 bytes at a time).
const NBYTES_MAX: usize = 255;

impl I2cBus for I2c {
    fn write(&mut self, addr: u8, bytes: &[u8]) -> Result<(), BusError> {
        if bytes.len() > NBYTES_MAX {
            return Err(BusError::Bus);
        }
        self.start(addr, bytes.len(), false, true);
        for &b in bytes {
            if self.wait(ISR_TXIS).is_err() {
                break; // NACK mid-write: fall through to finish()
            }
            unsafe { write_volatile((self.base + TXDR) as *mut u32, b as u32) };
        }
        self.finish()
    }

    fn read(&mut self, addr: u8, buf: &mut [u8]) -> Result<(), BusError> {
        if buf.len() > NBYTES_MAX {
            return Err(BusError::Bus);
        }
        self.start(addr, buf.len(), true, true);
        for b in buf.iter_mut() {
            if self.wait(ISR_RXNE).is_err() {
                break;
            }
            *b = unsafe { read_volatile((self.base + RXDR) as *const u32) } as u8;
        }
        self.finish()
    }

    fn write_read(&mut self, addr: u8, bytes: &[u8], buf: &mut [u8]) -> Result<(), BusError> {
        if bytes.len() > NBYTES_MAX || buf.len() > NBYTES_MAX {
            return Err(BusError::Bus);
        }
        self.start(addr, bytes.len(), false, false); // no autoend: repeated start
        for &b in bytes {
            if let Err(e) = self.wait(ISR_TXIS) {
                let _ = self.finish(); // hardware stops on NACK
                return Err(e);
            }
            unsafe { write_volatile((self.base + TXDR) as *mut u32, b as u32) };
        }
        if let Err(e) = self.wait(1 << 6) {
            let _ = self.finish();
            return Err(e);
        }
        // TC confirmed the write phase; restart WITHOUT the busy gate.
        self.start_raw(addr, buf.len(), true, true);
        for b in buf.iter_mut() {
            if self.wait(ISR_RXNE).is_err() {
                break;
            }
            *b = unsafe { read_volatile((self.base + RXDR) as *const u32) } as u8;
        }
        self.finish()
    }
}
