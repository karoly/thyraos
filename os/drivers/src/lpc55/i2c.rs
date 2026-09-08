//! A Flexcomm as an I2C master (UM11126 chapter 32).
//!
//! The master is a small state machine driven through `MSTCTL` and
//! read through `STAT`: wait for `MSTPENDING`, look at `MSTSTATE`
//! (0 idle, 1 receive ready, 2 transmit ready, 3 address NACKed,
//! 4 data NACKed), then write `MSTDAT` and continue, or start, or
//! stop (32.4.1, Table 609). `MSTCTL` is written whole every time,
//! never read-modify-written (32.6.9), and only while pending. The I2C
//! function does not use the Flexcomm FIFO (32.4).
//!
//! Timing is `CLKDIV` (the Flexcomm clock over `DIVVAL + 1`) and then
//! `MSTTIME`, whose two fields add two each and count the divided
//! clock for the SCL low and high halves (32.7.2.1). From the 12 MHz
//! FRO, `DIVVAL` 6 and both fields at their maximum give 12 MHz / 7 /
//! (9 + 9), about 95 kHz: standard mode, which every device speaks.
//!
//! Only P0.13 and P0.14 are true open-drain I2C pads on this part
//! (15.4.2.8); every other pin, including the ones NXP's own board
//! uses for its accelerometer, drives the bus as an ordinary pin with
//! the board's pull-ups doing the rest, which is how NXP's pin table
//! configures them (FUNC 5, pull-up, open-drain off).

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{BusError, I2cBus};

use super::syscon;

const CFG: usize = 0x800;
const STAT: usize = 0x804;
const CLKDIV: usize = 0x814;
const MSTCTL: usize = 0x820;
const MSTTIME: usize = 0x824;
const MSTDAT: usize = 0x828;
const PSELID: usize = 0xFF8;

const CFG_MSTEN: u32 = 1;
const STAT_MSTPENDING: u32 = 1;
const MSTCTL_CONTINUE: u32 = 1 << 0;
const MSTCTL_START: u32 = 1 << 1;
const MSTCTL_STOP: u32 = 1 << 2;
const PSELID_I2C: u32 = 3;

const STATE_IDLE: u32 = 0;
const STATE_RX_READY: u32 = 1;
const STATE_TX_READY: u32 = 2;
const STATE_ADDR_NACK: u32 = 3;
const STATE_DATA_NACK: u32 = 4;

pub struct I2c {
    base: usize,
}

impl I2c {
    /// Take Flexcomm `index` as an I2C master at about 95 kHz from
    /// the 12 MHz FRO. The pins are the caller's: `iocon` puts them on
    /// the Flexcomm's function with a pull-up.
    pub fn new(index: usize) -> I2c {
        let base = syscon::flexcomm_base(index);
        syscon::enable(syscon::flexcomm(index));
        syscon::flexcomm_clock(index, syscon::FlexcommClock::Fro12M);
        let i2c = I2c { base };
        i2c.set(PSELID, PSELID_I2C);
        i2c.set(CLKDIV, 6);
        i2c.set(MSTTIME, 7 | (7 << 4));
        i2c.set(CFG, CFG_MSTEN);
        i2c
    }

    fn reg(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn set(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// Wait for the master to want attention, and say what it wants.
    fn pending(&self) -> Result<u32, BusError> {
        for _ in 0..200_000u32 {
            let s = self.reg(STAT);
            if s & STAT_MSTPENDING != 0 {
                return Ok((s >> 1) & 0x7);
            }
        }
        Err(BusError::Timeout)
    }

    fn expect(&self, state: u32) -> Result<(), BusError> {
        match self.pending()? {
            s if s == state => Ok(()),
            STATE_ADDR_NACK | STATE_DATA_NACK => Err(BusError::Nack),
            _ => Err(BusError::Bus),
        }
    }

    fn start(&self, addr: u8, read: bool) -> Result<(), BusError> {
        self.expect(STATE_IDLE).or_else(|e| match e {
            // A previous transfer may have left the master pending in
            // another state; a stop brings it back to idle.
            BusError::Bus => {
                self.set(MSTCTL, MSTCTL_STOP);
                self.expect(STATE_IDLE)
            }
            e => Err(e),
        })?;
        self.set(MSTDAT, ((addr as u32) << 1) | read as u32);
        self.set(MSTCTL, MSTCTL_START);
        self.expect(if read { STATE_RX_READY } else { STATE_TX_READY })
    }

    fn stop(&self) -> Result<(), BusError> {
        self.set(MSTCTL, MSTCTL_STOP);
        self.expect(STATE_IDLE)
    }

    fn send(&self, bytes: &[u8]) -> Result<(), BusError> {
        for &b in bytes {
            self.set(MSTDAT, b as u32);
            self.set(MSTCTL, MSTCTL_CONTINUE);
            self.expect(STATE_TX_READY)?;
        }
        Ok(())
    }

    fn receive(&self, buf: &mut [u8]) -> Result<(), BusError> {
        let n = buf.len();
        for (i, b) in buf.iter_mut().enumerate() {
            *b = self.reg(MSTDAT) as u8;
            if i + 1 < n {
                self.set(MSTCTL, MSTCTL_CONTINUE);
                self.expect(STATE_RX_READY)?;
            }
        }
        Ok(())
    }
}

impl I2cBus for I2c {
    fn write(&mut self, addr: u8, bytes: &[u8]) -> Result<(), BusError> {
        let r = self.start(addr, false).and_then(|_| self.send(bytes));
        let s = self.stop();
        r.and(s)
    }

    fn read(&mut self, addr: u8, buf: &mut [u8]) -> Result<(), BusError> {
        if buf.is_empty() {
            return Ok(());
        }
        let r = self.start(addr, true).and_then(|_| self.receive(buf));
        let s = self.stop();
        r.and(s)
    }

    fn write_read(&mut self, addr: u8, bytes: &[u8], buf: &mut [u8]) -> Result<(), BusError> {
        // The repeated start: a fresh START while the master is pending
        // in transmit-ready, without a STOP in between.
        let r = self.start(addr, false).and_then(|_| self.send(bytes)).and_then(|_| {
            self.set(MSTDAT, ((addr as u32) << 1) | 1);
            self.set(MSTCTL, MSTCTL_START);
            self.expect(STATE_RX_READY)?;
            self.receive(buf)
        });
        let s = self.stop();
        r.and(s)
    }
}
