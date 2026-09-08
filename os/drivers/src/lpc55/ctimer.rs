//! CTIMER0 as a free-running microsecond timebase.
//!
//! Five identical 32-bit timers (UM11126 chapter 24); this uses the
//! first as a plain counter. The functional clock is chosen per
//! instance in `CTIMERCLKSELn` (reset 7, no clock) and the prescaler
//! divides by `PR + 1`, so from the main clock a 1 MHz count is exact
//! when the main clock is a whole number of megahertz. The counter is
//! 32 bits and wraps silently after 71 minutes; nothing here extends
//! it, and nothing needs to, unlike the 16-bit slices elsewhere.
//!
//! Any instance can also run PWM on its match outputs (24.7.1): match
//! 3 is the period and resets the counter, each enabled channel's
//! output goes LOW when the counter resets and HIGH at its own match,
//! a match of zero is permanently high and a match at or past the
//! period permanently low. Written that way round it is exactly an
//! active-low LED's on-time: the LED is lit from the reset until the
//! match. Duty changes go through the match shadow registers with
//! reload-on-reset enabled (`MCR.MRnRL`), so a new value takes effect
//! at a period boundary and never makes a runt pulse.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

/// CTIMER0 to CTIMER4 (UM11126 Table 538).
const BASES: [usize; 5] = [0x4000_8000, 0x4000_9000, 0x4002_8000, 0x4002_9000, 0x4002_A000];
const CTIMER0: usize = BASES[0];
const TCR: usize = CTIMER0 + 0x04;
const TC: usize = CTIMER0 + 0x08;
const PR: usize = CTIMER0 + 0x0C;
const MCR: usize = CTIMER0 + 0x14;
const CTCR: usize = CTIMER0 + 0x70;

const O_TCR: usize = 0x04;
const O_TC: usize = 0x08;
const O_PR: usize = 0x0C;
const O_MCR: usize = 0x14;
const O_MR: usize = 0x18;
const O_EMR: usize = 0x3C;
const O_CTCR: usize = 0x70;
const O_PWMC: usize = 0x74;
const O_MSR: usize = 0x78;

const TCR_CEN: u32 = 1 << 0;
const TCR_CRST: u32 = 1 << 1;
const MCR_MR3R: u32 = 1 << 10;
const MCR_MRRL_SHIFT: u32 = 24;

/// The clock gate and reset of each instance (Tables 56 and 57).
const GATES: [syscon::Periph; 5] = [
    syscon::TIMER0,
    syscon::Periph::new(1, 1 << 27),
    syscon::Periph::new(1, 1 << 22),
    syscon::Periph::new(2, 1 << 21),
    syscon::Periph::new(2, 1 << 22),
];

fn reg(instance: usize, off: usize) -> u32 {
    unsafe { read_volatile((BASES[instance] + off) as *const u32) }
}

fn set(instance: usize, off: usize, v: u32) {
    unsafe { write_volatile((BASES[instance] + off) as *mut u32, v) }
}

/// Start `instance` as an edge-aligned PWM at `hz` from the main clock
/// (`main_hz`), with `channel` (0 to 2) as the output. Returns the
/// period in counts, which [`pwm_duty`] takes an on-time out of; zero
/// if the instance or channel is out of range or the frequency does
/// not fit. The output starts off (match 0, permanently high).
pub fn pwm_up(instance: usize, channel: usize, main_hz: u32, hz: u32) -> u32 {
    if instance >= BASES.len() || channel > 2 || hz == 0 {
        return 0;
    }
    let period = main_hz / hz;
    if period < 2 {
        return 0;
    }
    syscon::enable(GATES[instance]);
    syscon::ctimer_clock(instance, syscon::CtimerClock::Main);
    set(instance, O_TCR, TCR_CRST);
    set(instance, O_CTCR, 0);
    set(instance, O_PR, 0);
    set(instance, O_EMR, 0);
    set(instance, O_MR + 3 * 4, period - 1);
    set(instance, O_MSR + 3 * 4, period - 1);
    set(instance, O_MR + channel * 4, 0);
    set(instance, O_MSR + channel * 4, 0);
    // Period resets the counter; both the period and the duty reload
    // from their shadows at that reset.
    set(
        instance,
        O_MCR,
        MCR_MR3R | (1 << (MCR_MRRL_SHIFT + 3)) | (1 << (MCR_MRRL_SHIFT + channel as u32)),
    );
    set(instance, O_PWMC, reg(instance, O_PWMC) | (1 << channel));
    set(instance, O_TCR, TCR_CEN);
    period
}

/// Set `channel`'s on-time to `on` counts of the period [`pwm_up`]
/// returned, taking effect at the next period boundary.
pub fn pwm_duty(instance: usize, channel: usize, on: u32) {
    if instance >= BASES.len() || channel > 2 {
        return;
    }
    set(instance, O_MSR + channel * 4, on);
}

/// `(period counts, on counts, counting)` as the instance's registers
/// say, for a status that reads the hardware rather than a note.
pub fn pwm_state(instance: usize, channel: usize) -> (u32, u32, bool) {
    if instance >= BASES.len() || channel > 2 {
        return (0, 0, false);
    }
    let a = reg(instance, O_TC);
    let b = reg(instance, O_TC);
    (
        reg(instance, O_MR + 3 * 4).wrapping_add(1),
        reg(instance, O_MSR + channel * 4),
        reg(instance, O_TCR) & TCR_CEN != 0 && a != b,
    )
}

/// Start CTIMER0 counting microseconds from the main clock, which is
/// `main_hz`. Returns the tick this actually produces, in Hz: the
/// prescaler only divides by integers, so a main clock that is not a
/// whole number of megahertz gives a slightly off tick, and the caller
/// should know.
pub fn micros_init(main_hz: u32) -> u32 {
    syscon::enable(syscon::TIMER0);
    syscon::ctimer_clock(0, syscon::CtimerClock::Main);
    let div = (main_hz / 1_000_000).max(1);
    unsafe {
        write_volatile(TCR as *mut u32, TCR_CRST);
        write_volatile(CTCR as *mut u32, 0); // timer mode, count the clock
        write_volatile(MCR as *mut u32, 0); // no matches
        write_volatile(PR as *mut u32, div - 1);
        write_volatile(TCR as *mut u32, TCR_CEN);
    }
    main_hz / div
}

/// Microseconds since [`micros_init`], 32 bits, wrapping.
pub fn micros() -> u32 {
    unsafe { read_volatile(TC as *const u32) }
}

/// Whether the counter is enabled, from the hardware.
pub fn running() -> bool {
    unsafe { read_volatile(TCR as *const u32) & TCR_CEN != 0 }
}
