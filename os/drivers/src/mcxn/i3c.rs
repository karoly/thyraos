//! An I3C controller driving an I2C-mode transfer.
//!
//! Two I3C blocks, `I3C0` at 0x4002_1000 and `I3C1` at 0x4002_2000
//! (header). The controller side is `MCONFIG` (+0x00), `MCTRL`
//! (+0x84), `MSTATUS` (+0x88), `MERRWARN` (+0x9C), `MDATACTRL` (+0xAC),
//! `MWDATAB`/`MWDATABE` (+0xB0/+0xB4, the latter marking the last
//! byte) and `MRDATAB` (+0xC0). A transfer is a request in `MCTRL`:
//! `REQUEST` 1 emits a start with `ADDR`, `DIR` and `TYPE` (0 I3C SDR,
//! 1 legacy I2C) and `RDTERM` bytes to read before an automatic stop
//! condition is prepared; `MSTATUS.MCTRLDONE` says the request went
//! out, `NACKED` that nobody answered, `RXPEND` that a byte waits,
//! `COMPLETE` that the message ended; `REQUEST` 2 emits a stop. All
//! from NXP's `fsl_i3c.c`, whose `I3C_MasterSetBaudRate` the baud
//! arithmetic below repeats: the push-pull rate from the functional
//! clock halved, the open-drain rate from that (doubled first when
//! `ODHPP` lets the open-drain high period run at push-pull speed),
//! and the I2C rate as an even or odd multiple of the open-drain low
//! period, whichever lands closer.
//!
//! The functional clock is `I3CnFCLKSEL` (SYSCON 0xB30 for I3C1: 1
//! PLL0, 2 the crystal, 3 FRO_HF) through `I3CnFCLKDIV` (0xB40).

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const MCONFIG: usize = 0x00;
const MCTRL: usize = 0x84;
const MSTATUS: usize = 0x88;
const MERRWARN: usize = 0x9C;
const MDATACTRL: usize = 0xAC;
const MWDATAB: usize = 0xB0;
const MWDATABE: usize = 0xB4;
const MRDATAB: usize = 0xC0;

const MCONFIG_MSTENA_ON: u32 = 1;
const MCONFIG_DISTO: u32 = 1 << 3;
const MCONFIG_PPBAUD_SHIFT: u32 = 8;
const MCONFIG_ODBAUD_SHIFT: u32 = 16;
const MCONFIG_ODHPP: u32 = 1 << 24;
const MCONFIG_SKEW_SHIFT: u32 = 25;
const MCONFIG_I2CBAUD_SHIFT: u32 = 28;

const MCTRL_REQUEST_START: u32 = 1;
const MCTRL_REQUEST_STOP: u32 = 2;
const MCTRL_TYPE_I2C: u32 = 1 << 4;
const MCTRL_DIR_READ: u32 = 1 << 8;
const MCTRL_ADDR_SHIFT: u32 = 9;
const MCTRL_RDTERM_SHIFT: u32 = 16;

const MSTATUS_STATE_MASK: u32 = 0x7;
const MSTATUS_NACKED: u32 = 1 << 5;
const MSTATUS_MCTRLDONE: u32 = 1 << 9;
const MSTATUS_COMPLETE: u32 = 1 << 10;
const MSTATUS_RXPEND: u32 = 1 << 11;
const MSTATUS_TXNOTFULL: u32 = 1 << 12;
const MSTATUS_ERRWARN: u32 = 1 << 15;
/// The write-one-to-clear flags of `MSTATUS`.
const MSTATUS_W1C: u32 = (1 << 8) | MSTATUS_MCTRLDONE | MSTATUS_COMPLETE | (1 << 13) | MSTATUS_ERRWARN;

const MDATACTRL_FLUSH: u32 = 0x3;
const MDATACTRL_RXCOUNT_MASK: u32 = 0x1F << 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// No acknowledge for the address.
    Nack,
    /// The controller reported an error (`MERRWARN` bits).
    Bus(u32),
    Timeout,
}

pub struct I3c {
    base: usize,
}

impl I3c {
    /// I3C `index` (0 or 1) as a controller with its functional clock
    /// from FRO_HF through `div`, and I2C transfers at `i2c_hz`. The
    /// caller routes the pins.
    pub fn new(index: usize, div: u32, i2c_hz: u32) -> I3c {
        let base = 0x4002_1000 + index * 0x1000;
        syscon::enable(syscon::i3c(index));
        syscon::i3c_clock(index, div);
        let this = I3c { base };
        let clock_hz = syscon::FRO_HF_48M_HZ / div.max(1);
        this.wr(MCONFIG, MCONFIG_MSTENA_ON | MCONFIG_DISTO | MCONFIG_ODHPP);
        this.set_baud(clock_hz, 4_000_000, 1_500_000, i2c_hz);
        this
    }

    fn rd(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn wr(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// NXP's `I3C_MasterSetBaudRate`, integer for integer.
    fn set_baud(&self, clock_hz: u32, pp_hz: u32, od_hz: u32, i2c_hz: u32) {
        let od_high = self.rd(MCONFIG) & MCONFIG_ODHPP != 0;
        let mut freq = clock_hz / 2;
        let mut div = (freq / pp_hz).max(1);
        if freq / div > pp_hz + pp_hz / 10 {
            div += 1;
        }
        let pp_baud = div - 1;
        freq /= div;
        let pp_low_ns = 1_000_000_000 / (2 * freq);
        let od_baud = if od_high {
            let mut d = ((2 * freq) / od_hz).max(2);
            if (2 * freq / d) > od_hz + od_hz / 10 {
                d += 1;
            }
            freq = (2 * freq) / d;
            d - 2
        } else {
            let mut d = (freq / od_hz).max(1);
            if freq / d > od_hz + od_hz / 10 {
                d += 1;
            }
            freq /= d;
            d - 1
        };
        let od_low_ns = (od_baud + 1) * pp_low_ns;
        let div_even = ((clock_hz / i2c_hz) / (2 * (pp_baud + 1) * (od_baud + 1))).max(1);
        let rate_even = 1_000_000_000 / (2 * div_even * od_low_ns);
        let div_odd = (((clock_hz / i2c_hz) / ((pp_baud + 1) * (od_baud + 1) - 1)) / 2).max(1);
        let rate_odd = 1_000_000_000 / ((2 * div_odd + 1) * od_low_ns);
        let err = |rate: u32| rate.abs_diff(i2c_hz) * 100 / i2c_hz;
        let i2c_baud = if err(rate_even) < 10 || err(rate_odd) < 10 {
            if err(rate_even) < err(rate_odd) {
                (div_even - 1) * 2
            } else {
                (div_odd - 1) * 2 + 1
            }
        } else if freq / div_even < i2c_hz {
            (div_even - 1) * 2
        } else {
            div_even * 2
        };
        let keep = self.rd(MCONFIG) & !((0xF << MCONFIG_PPBAUD_SHIFT) | (0xF << 12) | (0xFF << MCONFIG_ODBAUD_SHIFT) | (0xF << MCONFIG_I2CBAUD_SHIFT));
        self.wr(
            MCONFIG,
            keep | (pp_baud << MCONFIG_PPBAUD_SHIFT) | (od_baud << MCONFIG_ODBAUD_SHIFT) | ((i2c_baud & 0xF) << MCONFIG_I2CBAUD_SHIFT),
        );
    }

    fn spin(&self, ok: impl Fn(u32) -> bool) -> Result<u32, Error> {
        for _ in 0..1_000_000u32 {
            let st = self.rd(MSTATUS);
            if st & MSTATUS_ERRWARN != 0 {
                let e = self.rd(MERRWARN);
                self.wr(MERRWARN, e);
                self.wr(MSTATUS, MSTATUS_ERRWARN);
                if st & MSTATUS_NACKED != 0 {
                    return Err(Error::Nack);
                }
                return Err(Error::Bus(e));
            }
            if ok(st) {
                return Ok(st);
            }
        }
        Err(Error::Timeout)
    }

    fn begin(&self) {
        self.wr(MSTATUS, MSTATUS_W1C);
        self.wr(MDATACTRL, self.rd(MDATACTRL) | MDATACTRL_FLUSH);
        // Legacy I2C timing wants `SKEW` 1 (NXP sets it per start).
        self.wr(MCONFIG, (self.rd(MCONFIG) & !(0x7 << MCONFIG_SKEW_SHIFT)) | (1 << MCONFIG_SKEW_SHIFT));
    }

    fn start(&self, addr: u8, read: bool, rx: usize) -> Result<(), Error> {
        let ctrl = MCTRL_TYPE_I2C
            | MCTRL_REQUEST_START
            | if read { MCTRL_DIR_READ } else { 0 }
            | ((addr as u32) << MCTRL_ADDR_SHIFT)
            | ((rx.min(255) as u32) << MCTRL_RDTERM_SHIFT);
        self.wr(MSTATUS, MSTATUS_MCTRLDONE);
        self.wr(MCTRL, ctrl);
        let st = self.spin(|st| st & MSTATUS_MCTRLDONE != 0)?;
        if st & MSTATUS_NACKED != 0 {
            let _ = self.stop();
            return Err(Error::Nack);
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), Error> {
        self.wr(MCTRL, (self.rd(MCTRL) & !0x7) | MCTRL_REQUEST_STOP);
        self.spin(|st| st & MSTATUS_STATE_MASK == 0).map(|_| ())
    }

    /// An I2C write of `wbuf` to `addr`, then, if `rbuf` is not empty,
    /// a repeated start and a read into it, then a stop.
    pub fn i2c_write_read(&self, addr: u8, wbuf: &[u8], rbuf: &mut [u8]) -> Result<(), Error> {
        self.begin();
        if !wbuf.is_empty() || rbuf.is_empty() {
            self.start(addr, false, 0)?;
            for (i, &b) in wbuf.iter().enumerate() {
                self.spin(|st| st & MSTATUS_TXNOTFULL != 0)?;
                if i + 1 == wbuf.len() {
                    self.wr(MWDATABE, b as u32);
                } else {
                    self.wr(MWDATAB, b as u32);
                }
            }
            if !wbuf.is_empty() {
                self.spin(|st| st & MSTATUS_COMPLETE != 0)?;
                self.wr(MSTATUS, MSTATUS_COMPLETE);
            }
        }
        if !rbuf.is_empty() {
            self.start(addr, true, rbuf.len())?;
            for slot in rbuf.iter_mut() {
                self.spin(|st| st & MSTATUS_RXPEND != 0)?;
                *slot = self.rd(MRDATAB) as u8;
            }
            self.spin(|st| st & MSTATUS_COMPLETE != 0)?;
            self.wr(MSTATUS, MSTATUS_COMPLETE);
        }
        self.stop()
    }

    /// Whether anything answers `addr` in I2C mode: a start with no
    /// data, then a stop.
    pub fn i2c_probe(&self, addr: u8) -> bool {
        self.begin();
        let ok = self.start(addr, false, 0).is_ok();
        let _ = self.stop();
        let _ = self.rd(MDATACTRL) & MDATACTRL_RXCOUNT_MASK;
        ok
    }
}
