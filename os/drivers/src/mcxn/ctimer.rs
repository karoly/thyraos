//! CTIMER1 as a free-running microsecond timebase, and any CTIMER as
//! a PWM on its match outputs.
//!
//! Five identical 32-bit timers at 0x4000_C000, 0x1000 apart (header
//! `CTIMERn_BASE_NS`), the LPC block: `TCR`, `TC`, `PR`, `MCR`, `MR[4]`,
//! `EMR`, `CTCR`, `PWMC`, `MSR[4]` at the offsets `CTIMER_Type` gives.
//! The functional clock is chosen per instance in `CTIMERCLKSEL[n]`
//! (SYSCON 0x26C; 0 the 1 MHz clock, 1 PLL0, 3 FRO_HF, 4 FRO12M, 7
//! none, NXP's `k*_to_CTIMERn`) through `CTIMERCLKDIV[n]` (SYSCON
//! 0x3D0, reset halted), and the prescaler divides by `PR + 1`.
//!
//! The timebase counts FRO12M through a prescaler of 12: the meter
//! puts that FRO within 0.05 % of 12 MHz while FRO_HF, and so the PLL,
//! is 0.4 % high, and a timebase quoted in microseconds is better off
//! on the better oscillator. The counter wraps after 71 minutes;
//! nothing extends it and nothing needs to. CTIMER1 rather than 0
//! because the red LED's pad is CTIMER0's match 0 (`CT0_MAT0` on
//! function 4, NXP's ctimer example for this board), so CTIMER0 is
//! the PWM.
//!
//! PWM is the LPC scheme: match 3 is the period and resets the
//! counter, each enabled channel's output goes LOW at that reset and
//! HIGH at its own match, a match of zero is permanently high and a
//! match at or past the period permanently low. Written that way
//! round it is an active-low LED's on-time. Duty changes go through
//! the match shadow registers with reload-on-reset (`MCR.MRnRL`), so a
//! new value takes effect at a period boundary and never makes a runt
//! pulse. The PWM counts FRO_HF, 48 MHz nominal, which keeps it off
//! the core clock's business.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const BASES: [usize; 5] = [0x4000_C000, 0x4000_D000, 0x4000_E000, 0x4000_F000, 0x4001_0000];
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
/// The instance the microsecond timebase lives on.
const MICROS: usize = 1;

/// The clock gate and reset of each instance (`AHBCLKCTRL1` TIMER0
/// bit 26, TIMER1 27, TIMER2 22; `AHBCLKCTRL2` TIMER3 21, TIMER4 22).
const GATES: [syscon::Periph; 5] = [
    syscon::Periph::new(1, 1 << 26),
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

/// Start CTIMER1 counting microseconds from FRO12M. Returns the count
/// rate in Hz, 1 MHz exactly by the divider.
pub fn micros_init() -> u32 {
    syscon::enable(GATES[MICROS]);
    syscon::ctimer_clock(MICROS, syscon::CtimerClock::Fro12M);
    set(MICROS, O_TCR, TCR_CRST);
    set(MICROS, O_CTCR, 0); // timer mode, count the clock
    set(MICROS, O_MCR, 0); // no matches
    set(MICROS, O_PR, 12 - 1);
    set(MICROS, O_TCR, TCR_CEN);
    syscon::FRO12M_HZ / 12
}

/// Microseconds since [`micros_init`], 32 bits, wrapping.
pub fn micros() -> u32 {
    reg(MICROS, O_TC)
}

/// Whether the timebase counter is enabled, from the hardware.
pub fn running() -> bool {
    reg(MICROS, O_TCR) & TCR_CEN != 0
}

/// Start `instance` as an edge-aligned PWM at `hz` from FRO_HF, with
/// `channel` (0 to 2) as the output. Returns the period in counts,
/// which [`pwm_duty`] takes an on-time out of; zero if the instance
/// or channel is out of range, the instance is the timebase, or the
/// frequency does not fit. The output starts off (match 0,
/// permanently high).
pub fn pwm_up(instance: usize, channel: usize, hz: u32) -> u32 {
    if instance >= BASES.len() || instance == MICROS || channel > 2 || hz == 0 {
        return 0;
    }
    let period = syscon::FRO_HF_48M_HZ / hz;
    if period < 2 {
        return 0;
    }
    syscon::enable(GATES[instance]);
    syscon::ctimer_clock(instance, syscon::CtimerClock::FroHf);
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
