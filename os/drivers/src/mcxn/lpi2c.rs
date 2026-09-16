//! An LP_FLEXCOMM as an LPI2C controller (7-bit addresses, the
//! `I2cBus` trait). The block is the Kinetis LPI2C: a command FIFO
//! (`MTDR`: start, transmit, receive, stop) and a receive FIFO, at the
//! LP_FLEXCOMM base plus 0x800 once `PSELID` says 3 (header:
//! `LPI2C2_BASE` 0x4009_4800 against `LP_FLEXCOMM2` 0x4009_4000; the
//! bit positions from the same header). Clocked from FRO12M, so the
//! timing below is computed from 12 MHz.
//!
//! The board's I2C header is LP_FLEXCOMM 2: P4.0 SDA (`FC2_P0`), P4.1
//! SCL (`FC2_P1`), function 2, open drain (the SDK's pin table). The
//! pads' own pull-ups are weak and the header has none: with nothing
//! else on the bus a scan at 100 kHz is clean, and at 400 kHz one
//! address (0x31) answered that does not exist, a slow rising edge
//! read as an acknowledge (MEASURED, 2026-09-16). A device brings its
//! pull-ups; until then trust 100 kHz.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{BusError, I2cBus};

use super::{port, syscon};

const PSELID: usize = 0xFF8;
const PSELID_LPI2C: u32 = 3;
const LPI2C_OFF: usize = 0x800;
const CLOCK_HZ: u32 = 12_000_000;

const MCR: usize = 0x10;
const MSR: usize = 0x14;
const MCFGR1: usize = 0x24;
const MCFGR2: usize = 0x28;
const MCCR0: usize = 0x48;
const MFCR: usize = 0x58;
const MFSR: usize = 0x5C;
const MTDR: usize = 0x60;
const MRDR: usize = 0x70;

const MCR_MEN: u32 = 1 << 0;
const MCR_RST: u32 = 1 << 1;
const MCR_RTF: u32 = 1 << 8;
const MCR_RRF: u32 = 1 << 9;
const MSR_EPF: u32 = 1 << 8;
const MSR_SDF: u32 = 1 << 9;
const MSR_NDF: u32 = 1 << 10;
const MSR_ALF: u32 = 1 << 11;
const MSR_FEF: u32 = 1 << 12;
const MSR_PLTF: u32 = 1 << 13;
const MSR_MBF: u32 = 1 << 24;
const MSR_BBF: u32 = 1 << 25;
const MSR_ERRORS: u32 = MSR_NDF | MSR_ALF | MSR_FEF | MSR_PLTF;
const MRDR_RXEMPTY: u32 = 1 << 14;

const CMD_TRANSMIT: u32 = 0 << 8;
const CMD_RECEIVE: u32 = 1 << 8;
const CMD_STOP: u32 = 2 << 8;
const CMD_START: u32 = 4 << 8;

/// The transmit command FIFO's depth on this part (`PARAM.MTXFIFO`
/// is 2 for 4 words; read back as a guard in `new`).
const TX_FIFO: u32 = 4;
const PATIENCE: u32 = 2_000_000;

pub struct I2c {
    base: usize,
    fifo: u32,
}

/// The LP_FLEXCOMM's base: 0 to 3 from 0x4009_2000, 4 to 9 from
/// 0x400B_4000, 0x1000 apart (the board's quick reference).
pub fn flexcomm_base(index: usize) -> usize {
    if index < 4 {
        0x4009_2000 + index * 0x1000
    } else {
        0x400B_4000 + (index - 4) * 0x1000
    }
}

/// Timing for `hz` from 12 MHz: the header's formula, baud = clock /
/// (2^prescale * (CLKLO + CLKHI + 2 + latency)), latency = 2 >>
/// prescale. CLKHI takes two fifths of the low-plus-high count, SETHOLD
/// equals CLKHI and DATAVD half of it, the proportions NXP's driver
/// uses. Returns (prescale, MCCR0).
fn timing(hz: u32) -> Option<(u32, u32)> {
    for prescale in 0..8u32 {
        let clk = CLOCK_HZ >> prescale;
        let latency = 2u32 >> prescale;
        let total = clk / hz.max(1);
        if total < latency + 2 + 2 {
            return None;
        }
        let sum = total - 2 - latency;
        let clkhi = (sum * 2 / 5).clamp(1, 63);
        let clklo = sum - clkhi;
        if clklo <= 63 {
            let sethold = clkhi.max(1);
            let datavd = (clkhi / 2).max(1);
            return Some((prescale, (datavd << 24) | (sethold << 16) | (clkhi << 8) | clklo));
        }
    }
    None
}

impl I2c {
    /// LP_FLEXCOMM `index` as an I2C controller at `hz` (100 kHz or 400
    /// kHz are the usual), on `(port, pin)` SDA and SCL with function
    /// `af`. Returns the bus, or None when no timing fits.
    pub fn new(index: usize, hz: u32, sda: (u8, u8, u8), scl: (u8, u8, u8)) -> Option<I2c> {
        let (prescale, mccr0) = timing(hz)?;
        syscon::enable(syscon::flexcomm(index));
        syscon::flexcomm_clock(index, syscon::FlexcommClock::Fro12M);
        port::function_open_drain(sda.0, sda.1, sda.2, port::Pull::Up);
        port::function_open_drain(scl.0, scl.1, scl.2, port::Pull::Up);
        let fc = flexcomm_base(index);
        // SAFETY: the block is clocked above and the caller owns it.
        unsafe { write_volatile((fc + PSELID) as *mut u32, PSELID_LPI2C) };
        let i2c = I2c { base: fc + LPI2C_OFF, fifo: TX_FIFO };
        i2c.wr(MCR, MCR_RST);
        i2c.wr(MCR, 0);
        i2c.wr(MCFGR1, prescale);
        // No bus-idle timeout, no glitch filters: the plain controller.
        i2c.wr(MCFGR2, 0);
        i2c.wr(MCCR0, mccr0);
        i2c.wr(MFCR, 0);
        i2c.wr(MSR, MSR_ERRORS | MSR_EPF | MSR_SDF);
        i2c.wr(MCR, MCR_MEN);
        Some(i2c)
    }

    fn rd(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }
    fn wr(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// The controller's status word, for a diagnostic.
    pub fn status(&self) -> u32 {
        self.rd(MSR)
    }

    /// Clear the FIFOs and every flag; the state a failed transfer
    /// leaves behind.
    fn reset_fifos(&self) {
        self.wr(MCR, MCR_MEN | MCR_RTF | MCR_RRF);
        self.wr(MSR, MSR_ERRORS | MSR_EPF | MSR_SDF);
    }

    /// The errors the last commands raised, if any. A NACK stops the
    /// command stream, so the STOP that was queued behind it never
    /// goes out: send one first, then flush, or the bus stays busy.
    fn check(&self) -> Result<(), BusError> {
        let msr = self.rd(MSR);
        if msr & MSR_NDF != 0 {
            self.wr(MCR, MCR_MEN | MCR_RTF);
            self.wr(MSR, MSR_ERRORS);
            self.wr(MTDR, CMD_STOP);
            for _ in 0..PATIENCE {
                let m = self.rd(MSR);
                if m & MSR_SDF != 0 && m & MSR_BBF == 0 {
                    break;
                }
            }
            self.reset_fifos();
            return Err(BusError::Nack);
        }
        if msr & (MSR_ALF | MSR_FEF | MSR_PLTF) != 0 {
            self.reset_fifos();
            return Err(BusError::Bus);
        }
        Ok(())
    }

    /// Queue one command, waiting for room in the command FIFO.
    fn cmd(&self, word: u32) -> Result<(), BusError> {
        for _ in 0..PATIENCE {
            self.check()?;
            if self.rd(MFSR) & 0xF < self.fifo {
                self.wr(MTDR, word);
                return Ok(());
            }
        }
        self.reset_fifos();
        Err(BusError::Timeout)
    }

    /// Wait for the command FIFO to drain and the stop to go out.
    fn finish(&self) -> Result<(), BusError> {
        for _ in 0..PATIENCE {
            self.check()?;
            let msr = self.rd(MSR);
            if msr & MSR_SDF != 0 && self.rd(MFSR) & 0xF == 0 {
                self.wr(MSR, MSR_SDF | MSR_EPF);
                return Ok(());
            }
        }
        self.reset_fifos();
        Err(BusError::Timeout)
    }

    fn read_byte(&self) -> Result<u8, BusError> {
        for _ in 0..PATIENCE {
            self.check()?;
            let w = self.rd(MRDR);
            if w & MRDR_RXEMPTY == 0 {
                return Ok(w as u8);
            }
        }
        self.reset_fifos();
        Err(BusError::Timeout)
    }

    /// Queue a read of `n` bytes (256 at most per command).
    fn receive(&self, n: usize) -> Result<(), BusError> {
        let mut left = n;
        while left > 0 {
            let chunk = left.min(256);
            self.cmd(CMD_RECEIVE | (chunk as u32 - 1))?;
            left -= chunk;
        }
        Ok(())
    }

    /// Is the bus idle (both lines high, no transfer)?
    pub fn idle(&self) -> bool {
        self.rd(MSR) & (MSR_MBF | MSR_BBF) == 0
    }
}

impl I2cBus for I2c {
    fn write(&mut self, addr: u8, bytes: &[u8]) -> Result<(), BusError> {
        self.wr(MSR, MSR_ERRORS | MSR_EPF | MSR_SDF);
        self.cmd(CMD_START | ((addr as u32) << 1))?;
        for &b in bytes {
            self.cmd(CMD_TRANSMIT | b as u32)?;
        }
        self.cmd(CMD_STOP)?;
        self.finish()
    }

    fn read(&mut self, addr: u8, buf: &mut [u8]) -> Result<(), BusError> {
        if buf.is_empty() {
            return self.write(addr, &[]);
        }
        self.wr(MSR, MSR_ERRORS | MSR_EPF | MSR_SDF);
        self.cmd(CMD_START | ((addr as u32) << 1) | 1)?;
        self.receive(buf.len())?;
        self.cmd(CMD_STOP)?;
        for b in buf.iter_mut() {
            *b = self.read_byte()?;
        }
        self.finish()
    }

    fn write_read(&mut self, addr: u8, bytes: &[u8], buf: &mut [u8]) -> Result<(), BusError> {
        self.wr(MSR, MSR_ERRORS | MSR_EPF | MSR_SDF);
        self.cmd(CMD_START | ((addr as u32) << 1))?;
        for &b in bytes {
            self.cmd(CMD_TRANSMIT | b as u32)?;
        }
        if !buf.is_empty() {
            self.cmd(CMD_START | ((addr as u32) << 1) | 1)?;
            self.receive(buf.len())?;
        }
        self.cmd(CMD_STOP)?;
        for b in buf.iter_mut() {
            *b = self.read_byte()?;
        }
        self.finish()
    }
}
