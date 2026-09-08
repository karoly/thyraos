//! The real-time clock (UM11126 chapter 27): a 32-bit counter of
//! seconds in the always-on domain, here counting Unix time.
//!
//! The block has no calendar; `COUNT` is seconds and software does the
//! arithmetic. Its ordering rules: `CTRL.SWRESET` is set at reset and
//! must be cleared, alone, before any other write; `COUNT` is writable
//! only while `RTC_EN` is clear; the first count comes a second after
//! `RTC_EN` is set (27.6.3, Table 569). The clock is the 32 kHz
//! oscillator the PMC selects in `RTCOSC32K.SEL`: the FRO32K by
//! default, the crystal once it is powered and `STATUSCLK.XTAL32KOK`
//! says it runs (13.4.15, 13.4.12). `GPREG0` to `GPREG7` survive
//! everything short of removing power (27.4.4), and one of them holds
//! a signature so a boot can tell a kept clock from a fresh one.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const RTC: usize = 0x4002_C000;
const CTRL: usize = RTC + 0x00;
const COUNT: usize = RTC + 0x08;
const GPREG0: usize = RTC + 0x40;

const CTRL_SWRESET: u32 = 1 << 0;
const CTRL_RTC_EN: u32 = 1 << 7;
const CTRL_RTC_OSC_PD: u32 = 1 << 8;

const PMC: usize = 0x4002_0000;
const STATUSCLK: usize = PMC + 0x74;
const RTCOSC32K: usize = PMC + 0x98;
const PDRUNCFGCLR0: usize = PMC + 0xC8;
const STATUSCLK_XTAL32KOK: u32 = 1;
const RTCOSC32K_SEL_XTAL: u32 = 1;
const PDEN_FRO32K: u32 = 1 << 6;
const PDEN_XTAL32K: u32 = 1 << 7;

/// "This clock was set once": the boot that finds it knows the count
/// is a time and not a boot-relative number.
const SIGNATURE: u32 = 0x5254_4331; // "RTC1"

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The on-chip 32 kHz FRO, some percent off.
    Fro32K,
    /// The board's 32.768 kHz crystal.
    Xtal32K,
}

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// Bring the RTC up without disturbing a count that survived the last
/// reset. Powers the crystal too, so [`source`] can move to it once it
/// runs. Returns whether the count was kept from before this boot.
pub fn init() -> bool {
    syscon::enable(syscon::RTC);
    // Both oscillators on: the FRO32K runs the clock now, the crystal
    // takes a while to start and is adopted later.
    set(PDRUNCFGCLR0, PDEN_FRO32K | PDEN_XTAL32K);
    let ctrl = reg(CTRL);
    let kept = ctrl & CTRL_SWRESET == 0 && ctrl & CTRL_RTC_EN != 0 && reg(GPREG0) == SIGNATURE;
    if ctrl & CTRL_SWRESET != 0 {
        set(CTRL, 0); // out of reset, oscillator on, nothing else
    }
    if reg(CTRL) & CTRL_RTC_EN == 0 {
        set(CTRL, (reg(CTRL) & !CTRL_RTC_OSC_PD) | CTRL_RTC_EN);
    }
    kept
}

/// Which oscillator drives the clock right now, and whether the
/// crystal is ready; if it is and the clock still runs on the FRO,
/// switch to the crystal first.
pub fn source() -> Source {
    let crystal_ok = reg(STATUSCLK) & STATUSCLK_XTAL32KOK != 0;
    if crystal_ok && reg(RTCOSC32K) & RTCOSC32K_SEL_XTAL == 0 {
        set(RTCOSC32K, reg(RTCOSC32K) | RTCOSC32K_SEL_XTAL);
    }
    if reg(RTCOSC32K) & RTCOSC32K_SEL_XTAL != 0 {
        Source::Xtal32K
    } else {
        Source::Fro32K
    }
}

/// Whether the count has been set since power was applied.
pub fn is_set() -> bool {
    reg(GPREG0) == SIGNATURE
}

/// Seconds since the Unix epoch, if the clock has been set. Read twice
/// and compared, as the manual asks of a counter on another clock.
pub fn now() -> Option<u32> {
    if !is_set() {
        return None;
    }
    loop {
        let a = reg(COUNT);
        let b = reg(COUNT);
        if a == b {
            return Some(a);
        }
    }
}

/// Set the count to `unix` seconds. The block only takes a write with
/// `RTC_EN` clear, so the clock stops for the write and restarts; its
/// first count comes one second later.
pub fn set_now(unix: u32) {
    let ctrl = reg(CTRL) & !CTRL_SWRESET;
    set(CTRL, ctrl & !CTRL_RTC_EN);
    set(COUNT, unix);
    set(CTRL, ctrl | CTRL_RTC_EN);
    set(GPREG0, SIGNATURE);
}

/// `(year, month, day, hour, minute, second)` of a Unix time, UTC.
/// Howard Hinnant's civil-from-days, exact for every 32-bit input.
pub fn civil(unix: u32) -> (u16, u8, u8, u8, u8, u8) {
    let days = (unix / 86_400) as i64;
    let rem = unix % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let y = if m <= 2 { y + 1 } else { y } as u16;
    (y, m, d, (rem / 3600) as u8, (rem % 3600 / 60) as u8, (rem % 60) as u8)
}

/// The inverse of [`civil`]: Unix seconds for a UTC calendar time.
pub fn unix(y: u16, m: u8, d: u8, h: u8, mi: u8, s: u8) -> u32 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m as i64 - 3 } else { m as i64 + 9 };
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    (days * 86_400 + h as i64 * 3600 + mi as i64 * 60 + s as i64) as u32
}
