//! RTC: the calendar in the hibernate domain, clocked at 32.768 kHz.
//!
//! The block sits in the hibernate domain, which a system reset does
//! not touch, so a running calendar survives resets and reflashes and
//! `init` is deliberately idempotent: the proof "time kept ticking
//! across a reflash" falls out of normal use, the same way it does on
//! the DISCO.
//!
//! Two facts shape everything here, both from the XMC4700 CMSIS header
//! and Infineon's own `xmc_rtc.c`:
//!
//! - **The registers are not directly writable.** The hibernate domain
//!   hangs off a serial interface, and a write is a transfer that takes
//!   time. `SCU_GENERAL.MIRRSTS` has one bit per register that is busy;
//!   writing while a bit is set loses the write silently. Every write
//!   below waits for its own bit first, and the wait is bounded so a
//!   domain that never came up costs an error rather than the boot.
//! - **The day and month fields count from zero.** `DA` holds day
//!   minus one and `MO` holds January as 0, while `YE` holds the whole
//!   year. The conversion happens at this boundary so callers use the
//!   ordinary 1-based calendar.
//!
//! The clock source is the internal 32.768 kHz oscillator (fOSI) by
//! default, because it needs no crystal and is therefore always there.
//! It is an RC oscillator and drifts by a percent or so, which is why
//! `ntp` exists; a board that populates the ultra-low-power crystal can
//! ask for [`Source::Ulp`] and keep better time.

use core::ptr::{read_volatile, write_volatile};

const RTC: usize = 0x5000_4A00;
const CTR: usize = RTC + 0x04;
const TIM0: usize = RTC + 0x20;
const TIM1: usize = RTC + 0x24;

const CTR_ENB: u32 = 1 << 0;
/// fRTC divided by DIV+1 is the second tick, so 32767 turns the
/// 32.768 kHz source into 1 Hz. The field is the top half of CTR.
const CTR_DIV_SHIFT: u32 = 16;
const DIV_1HZ: u32 = 32767;

// Absolute addresses, each read off the CMSIS header's own struct
// comment rather than counted from a base: MIRRSTS is 0xC4 into
// SCU_GENERAL and HDCR is 0x0C into SCU_HIBERNATE, and both sit behind
// reserved holes that make an arithmetic slip a bus fault rather than a
// wrong value. Guessing them cost exactly that.
const MIRRSTS: usize = 0x5000_40C4;
const MIRR_HDCR: u32 = 1 << 3;
const MIRR_RTC_CTR: u32 = 1 << 8;
const MIRR_RTC_TIM0: u32 = 1 << 11;
const MIRR_RTC_TIM1: u32 = 1 << 12;

const PWRSTAT: usize = 0x5000_4200;
const PWRSET: usize = 0x5000_4204;
const PWR_HIB: u32 = 1 << 0;

const RSTSTAT: usize = 0x5000_4400;
const RSTSET: usize = 0x5000_4404;
const RSTCLR: usize = 0x5000_4408;
const RST_HIBRS: u32 = 1 << 9;

const HDCR: usize = 0x5000_430C;
const HDCR_RCS: u32 = 1 << 6;

/// Long enough for a hibernate-domain transfer (a few 32 kHz cycles at
/// a 144 MHz core) with room to spare, short enough that a domain that
/// never powers up does not hang the board.
const SPINS: u32 = 2_000_000;

/// Which 32.768 kHz oscillator drives the calendar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// The internal RC oscillator: always present, about a percent off.
    Osi,
    /// The ultra-low-power crystal, when a board populates one.
    Ulp,
}

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// Wait for one register's mirror transfer to finish. False on timeout,
/// which means the caller must not write: the write would be lost.
fn mirror_idle(bit: u32) -> bool {
    for _ in 0..SPINS {
        if reg(MIRRSTS) & bit == 0 {
            return true;
        }
    }
    false
}

/// Power the hibernate domain and take it out of reset. Both steps are
/// conditional: doing them unconditionally would reset a calendar that
/// is already keeping time, which is exactly what must survive.
fn hibernate_domain_up() -> bool {
    if reg(PWRSTAT) & PWR_HIB == 0 {
        set(PWRSET, PWR_HIB);
        let mut ok = false;
        for _ in 0..SPINS {
            if reg(PWRSTAT) & PWR_HIB != 0 {
                ok = true;
                break;
            }
        }
        if !ok {
            return false;
        }
    }
    if reg(RSTSTAT) & RST_HIBRS != 0 {
        set(RSTCLR, RST_HIBRS);
        for _ in 0..SPINS {
            if reg(RSTSTAT) & RST_HIBRS == 0 {
                return true;
            }
        }
        return false;
    }
    true
}

/// Bring the calendar up. Returns the clock source and whether it was
/// already running, which is the same as "the time survived the last
/// reset"; `None` when the hibernate domain does not answer.
///
/// Idempotent on purpose: a calendar that is already counting is left
/// alone, prescaler and all.
pub fn init() -> Option<(Source, bool)> {
    if !hibernate_domain_up() {
        return None;
    }
    // A stuck TIM0 transfer freezes the calendar for good, and the
    // domain outlives resets and reflashes, so nothing short of
    // removing power clears it by itself. A frozen calendar is worth
    // nothing, so trade it for a working one: the domain reset below
    // is the only thing found that clears the mirror, at the cost of
    // zeroing the count. Nothing in this driver writes TIM0, so this is
    // for a board that got there some other way.
    if view_frozen() {
        set(RSTSET, RST_HIBRS);
        for _ in 0..SPINS {
            if reg(RSTSTAT) & RST_HIBRS != 0 {
                break;
            }
        }
        set(RSTCLR, RST_HIBRS);
        for _ in 0..SPINS {
            if reg(RSTSTAT) & RST_HIBRS == 0 {
                break;
            }
        }
    }

    let running = reg(CTR) & CTR_ENB != 0;
    let source = if reg(HDCR) & HDCR_RCS != 0 { Source::Ulp } else { Source::Osi };
    if running {
        return Some((source, true));
    }

    // Nothing is counting, so pick the source that needs no crystal and
    // start the prescaler. Selecting the source is a hibernate-domain
    // write like any other.
    if !mirror_idle(MIRR_HDCR) {
        return None;
    }
    set(HDCR, reg(HDCR) & !HDCR_RCS); // fOSI
    if !mirror_idle(MIRR_RTC_CTR) {
        return None;
    }
    set(CTR, (DIV_1HZ << CTR_DIV_SHIFT) | CTR_ENB);
    Some((Source::Osi, false))
}

/// The calendar now, as `(hour, minute, second, year, month, day)`,
/// with month and day 1-based.
pub fn now() -> (u8, u8, u8, u16, u8, u8) {
    // TIM0 first, then TIM1: the fields that roll over fastest are in
    // TIM0, so reading it first is the ordering that can only be stale
    // by a whole second rather than by a year.
    let t0 = reg(TIM0);
    let t1 = reg(TIM1);
    (
        ((t0 >> 16) & 0x1f) as u8,
        ((t0 >> 8) & 0x3f) as u8,
        (t0 & 0x3f) as u8,
        ((t1 >> 16) & 0xffff) as u16,
        (((t1 >> 8) & 0x0f) as u8) + 1,
        (((t0 >> 24) & 0x1f) as u8) + 1,
    )
}

/// Whether the CPU's view of the calendar is frozen.
///
/// A half-written time pair leaves the transfer waiting forever (see
/// [`write_time`]), and every later update to those registers, the
/// counter's own included, queues behind it. `now` then keeps
/// returning the same reading while the counter underneath keeps time.
pub fn view_frozen() -> bool {
    reg(MIRRSTS) & MIRR_RTC_TIM0 != 0
}

/// Write both halves of the calendar, TIM0 first.
///
/// The pair is the unit, and this is the whole subtlety of the block.
/// From the reference manual, section 10.3: "For consistent write to
/// the timer registers TIM0 and TIM1, the register TIM0 has to be
/// written before the register TIM1. Transfer of the new values from
/// the register mirror starts only after both registers have been
/// written."
///
/// So writing TIM0 on its own does not merely fail: it arms a transfer
/// that can never start, which wedges the register's mirror bit
/// permanently and freezes the calendar as software sees it. Setting
/// only the time or only the date therefore still writes both, reading
/// the half that is not changing back out of the mirror first.
///
/// The counter keeps running throughout, which is the manual's own
/// order in section 10.8.1: enable, then program.
fn write_time(raw0: u32, raw1: u32) -> bool {
    if !mirror_idle(MIRR_RTC_TIM0) {
        return false;
    }
    set(TIM0, raw0);
    if !mirror_idle(MIRR_RTC_TIM1) {
        return false;
    }
    set(TIM1, raw1);
    // Only now does the transfer start; wait for it so a caller that
    // reads back immediately sees the value in the domain, not just in
    // the mirror.
    mirror_idle(MIRR_RTC_TIM0) && mirror_idle(MIRR_RTC_TIM1)
}

pub fn set_hms(h: u8, m: u8, s: u8) -> bool {
    let date = reg(TIM0) & 0x1f00_0000; // the day, which is not changing
    write_time(
        date | ((h as u32 & 0x1f) << 16) | ((m as u32 & 0x3f) << 8) | (s as u32 & 0x3f),
        reg(TIM1),
    )
}

/// `month` and `day` are 1-based; the hardware's fields are not, so
/// both lose one on the way in.
pub fn set_ymd(year: u16, month: u8, day: u8) -> bool {
    let time = reg(TIM0) & 0x001f_3f3f; // the clock, which is not changing
    let dow = reg(TIM1) & 0x7;
    write_time(
        time | ((day.saturating_sub(1) as u32 & 0x1f) << 24),
        dow | ((month.saturating_sub(1) as u32 & 0x0f) << 8) | ((year as u32) << 16),
    )
}
