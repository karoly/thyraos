//! The calendar: `RTC0` at 0x4004_C000 in the VBAT domain (header).
//!
//! This is the Kinetis "IRTC", not the LPC's seconds counter: 16-bit
//! registers holding a broken-down date (`YEARMON`, `DAYS`, `HOURMIN`,
//! `SECONDS`), the year as a signed offset from 2112 (NXP's
//! `IRTC_BASE_YEAR`), write-protected until four byte writes of 0x00,
//! 0x40, 0xC0, 0x80 to `STATUS` unlock it (`IRTC_SetWriteProtection`),
//! and clocked by `CTRL.CLK_SEL`: 0 the VBAT domain's 16 kHz FRO, 1 the
//! 32 kHz crystal. The FRO is switched on through `VBAT0 FROCTLA`,
//! locked, and routed with `FROCLKE` (`CLOCK_SetupClk16KClocking`);
//! the crystal through `OSCCTLA` with a bounded wait on `STATUSA
//! OSC_RDY` (`CLOCK_SetupOsc32KClocking`): a board without the crystal
//! stays on the FRO and says so.
//!
//! Whether the date has been set since power came on is kept in the
//! unused alarm's year register, which the domain retains as long as
//! the counters do.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const RTC: usize = 0x4004_C000;
const YEARMON: usize = RTC + 0x00;
const DAYS: usize = RTC + 0x02;
const HOURMIN: usize = RTC + 0x04;
const SECONDS: usize = RTC + 0x06;
const ALM_YEARMON: usize = RTC + 0x08;
const CTRL: usize = RTC + 0x10;
const STATUS: usize = RTC + 0x12;

const CTRL_SWR: u16 = 1 << 8;
const CTRL_CLK_SEL_32K: u16 = 1 << 9;
const STATUS_INVAL: u16 = 1 << 0;
const STATUS_WRITE_PROT_EN: u16 = 1 << 1;
const BASE_YEAR: i32 = 2112;
/// The signature in the alarm's year register: a year offset of 0x5A
/// and month 1, which fits the fields that register keeps (bits 4 to
/// 7 of it read as zero, so a signature must not use them).
const SIGNATURE: u16 = 0x5A01;

const VBAT: usize = 0x4005_9000;
const VBAT_STATUSA: usize = VBAT + 0x10;
const VBAT_OSCCTLA: usize = VBAT + 0x100;
const VBAT_OSCCTLB: usize = VBAT + 0x104;
const VBAT_OSCLCKA: usize = VBAT + 0x118;
const VBAT_OSCLCKB: usize = VBAT + 0x11C;
const VBAT_OSCCLKE: usize = VBAT + 0x120;
const VBAT_FROCTLA: usize = VBAT + 0x200;
const VBAT_FROCTLB: usize = VBAT + 0x204;
const VBAT_FROLCKA: usize = VBAT + 0x218;
const VBAT_FROLCKB: usize = VBAT + 0x21C;
const VBAT_FROCLKE: usize = VBAT + 0x220;
/// Every VBAT control has a "B" twin that must hold its bitwise
/// inverse (`FROCTLB.INVERSE`, one bit; `OSCCTLB.INVERSE`, twenty)
/// before the setting takes; NXP writes both, and skipping the twin
/// left the RTC without a clock and its first register access hanging
/// the bus, probe included (2026-09-09).
const OSCCTLB_INVERSE_MASK: u32 = 0xF_FFFF;
const FROCTLB_INVERSE_MASK: u32 = 0x1;
const STATUSA_OSC_RDY: u32 = 1 << 5;
const OSCCTLA_OSC_EN: u32 = 1 << 0;
const OSCCTLA_CAP_SEL_EN: u32 = 1 << 7;
const OSCCTLA_MODE_EN_MASK: u32 = 0x3 << 16;
const FROCTLA_FRO_EN: u32 = 1 << 0;
const LOCK: u32 = 1;
/// `CLKE`: bit 0 to the VBAT domain (the RTC), bit 1 to the system
/// domain, bit 3 to the main clock tree (NXP's `kCLOCK_Clk16KToVbat`,
/// `ToVsys`, `ToMain`; the RTC example routes VBAT and main).
const CLKE_VBAT_AND_MAIN: u32 = 0x9;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The VBAT domain's 16 kHz FRO, some percent off.
    Fro16K,
    /// The board's 32.768 kHz crystal.
    Xtal32K,
}

fn r16(addr: usize) -> u16 {
    unsafe { read_volatile(addr as *const u16) }
}

fn w16(addr: usize, v: u16) {
    unsafe { write_volatile(addr as *mut u16, v) }
}

fn r32(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn w32(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// The unlock sequence; false if the block stays protected.
fn unlock() -> bool {
    for _ in 0..255 {
        if r16(STATUS) & STATUS_WRITE_PROT_EN == 0 {
            return true;
        }
        for b in [0x00u8, 0x40, 0xC0, 0x80] {
            unsafe { write_volatile(STATUS as *mut u8, b) };
        }
    }
    r16(STATUS) & STATUS_WRITE_PROT_EN == 0
}

/// Bring the calendar up without disturbing a count that survived the
/// last reset: the 16 kHz FRO on and routed, the crystal started if it
/// will, the block unlocked. Returns whether a set date was kept.
pub fn init() -> bool {
    // The 16 kHz FRO first, twin register and all
    // (`CLOCK_SetupClk16KClocking`): the RTC's registers are clocked
    // by it, and touching them without it hangs the bus.
    let ctl = r32(VBAT_FROCTLA) | FROCTLA_FRO_EN;
    w32(VBAT_FROCTLA, ctl);
    w32(VBAT_FROCTLB, !ctl & FROCTLB_INVERSE_MASK);
    w32(VBAT_FROLCKA, r32(VBAT_FROLCKA) | LOCK);
    w32(VBAT_FROLCKB, r32(VBAT_FROLCKB) & !LOCK);
    w32(VBAT_FROCLKE, r32(VBAT_FROCLKE) | CLKE_VBAT_AND_MAIN);
    // The crystal too (`CLOCK_SetupOsc32KClocking`), without waiting
    // for it: `source` adopts it once `STATUSA.OSC_RDY` says so.
    if r32(VBAT_OSCCTLA) & OSCCTLA_OSC_EN == 0 {
        let osc = (r32(VBAT_OSCCTLA) & !OSCCTLA_MODE_EN_MASK) | OSCCTLA_CAP_SEL_EN | OSCCTLA_OSC_EN;
        w32(VBAT_OSCCTLA, osc);
        w32(VBAT_OSCCTLB, !osc & OSCCTLB_INVERSE_MASK);
        w32(VBAT_OSCLCKA, LOCK);
        w32(VBAT_OSCLCKB, r32(VBAT_OSCLCKB) & !LOCK);
        w32(VBAT_OSCCLKE, r32(VBAT_OSCCLKE) | CLKE_VBAT_AND_MAIN);
    }
    syscon::enable(syscon::RTC);
    unlock();
    is_set()
}

/// Which oscillator drives the calendar; if the crystal is ready and
/// the FRO still drives it, switch to the crystal first.
pub fn source() -> Source {
    let crystal_ok = r32(VBAT_STATUSA) & STATUSA_OSC_RDY != 0;
    if crystal_ok && r16(CTRL) & CTRL_CLK_SEL_32K == 0 && unlock() {
        w16(CTRL, r16(CTRL) | CTRL_CLK_SEL_32K);
    }
    if r16(CTRL) & CTRL_CLK_SEL_32K != 0 {
        Source::Xtal32K
    } else {
        Source::Fro16K
    }
}

/// Whether the date has been set since power was applied.
pub fn is_set() -> bool {
    r16(ALM_YEARMON) == SIGNATURE && r16(STATUS) & STATUS_INVAL == 0
}

fn read_fields() -> (u16, u8, u8, u8, u8, u8) {
    let ym = r16(YEARMON);
    let year = (BASE_YEAR + ((ym >> 8) as u8 as i8) as i32) as u16;
    let month = (ym & 0xF) as u8;
    let day = (r16(DAYS) & 0x1F) as u8;
    let hm = r16(HOURMIN);
    let hour = ((hm >> 8) & 0x1F) as u8;
    let minute = (hm & 0x3F) as u8;
    let second = (r16(SECONDS) & 0x3F) as u8;
    (year, month, day, hour, minute, second)
}

/// Seconds since the Unix epoch, if the calendar has been set. Read
/// twice and compared, since the fields tick on another clock.
pub fn now() -> Option<u32> {
    if !is_set() {
        return None;
    }
    loop {
        let a = read_fields();
        let b = read_fields();
        if a == b {
            return Some(unix(a.0, a.1, a.2, a.3, a.4, a.5));
        }
    }
}

/// Set the calendar to `unix` seconds, UTC.
pub fn set_now(unix_secs: u32) -> bool {
    if !unlock() {
        return false;
    }
    let (y, m, d, h, mi, s) = civil(unix_secs);
    let yoff = (y as i32 - BASE_YEAR) as i8 as u8;
    // Day of week (0 Sunday): Zeller-free from the day count.
    let dow = (((unix_secs / 86_400) + 4) % 7) as u16;
    w16(YEARMON, ((yoff as u16) << 8) | m as u16);
    w16(DAYS, (dow << 8) | d as u16);
    w16(HOURMIN, ((h as u16) << 8) | mi as u16);
    w16(SECONDS, s as u16);
    w16(ALM_YEARMON, SIGNATURE);
    true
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

/// The raw counter words, for `/dev/rtc0`: `(YEARMON, DAYS, HOURMIN,
/// SECONDS, ALM_YEARMON)`.
pub fn raw() -> (u16, u16, u16, u16, u16) {
    (r16(YEARMON), r16(DAYS), r16(HOURMIN), r16(SECONDS), r16(ALM_YEARMON))
}

/// Whether the block reports its time invalid (`STATUS.INVAL_BIT`,
/// set after the domain lost power) and whether it is write-locked.
pub fn flags() -> (bool, bool) {
    let st = r16(STATUS);
    (st & STATUS_INVAL != 0, st & STATUS_WRITE_PROT_EN != 0)
}

/// Software reset of the block: everything back to defaults, the
/// date included. Only `date` after this makes sense.
pub fn reset() {
    if unlock() {
        w16(CTRL, r16(CTRL) | CTRL_SWR);
        w16(CTRL, r16(CTRL) & !CTRL_SWR);
    }
}
