//! CTIMER0 as a free-running microsecond timebase.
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
//! nothing extends it and nothing needs to.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const BASES: [usize; 5] = [0x4000_C000, 0x4000_D000, 0x4000_E000, 0x4000_F000, 0x4001_0000];
const O_TCR: usize = 0x04;
const O_TC: usize = 0x08;
const O_PR: usize = 0x0C;
const O_MCR: usize = 0x14;
const O_CTCR: usize = 0x70;

const TCR_CEN: u32 = 1 << 0;
const TCR_CRST: u32 = 1 << 1;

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

/// Start CTIMER0 counting microseconds from FRO12M. Returns the count
/// rate in Hz, 1 MHz exactly by the divider.
pub fn micros_init() -> u32 {
    syscon::enable(GATES[0]);
    syscon::ctimer_clock(0, syscon::CtimerClock::Fro12M);
    set(0, O_TCR, TCR_CRST);
    set(0, O_CTCR, 0); // timer mode, count the clock
    set(0, O_MCR, 0); // no matches
    set(0, O_PR, 12 - 1);
    set(0, O_TCR, TCR_CEN);
    syscon::FRO12M_HZ / 12
}

/// Microseconds since [`micros_init`], 32 bits, wrapping.
pub fn micros() -> u32 {
    reg(0, O_TC)
}

/// Whether the counter is enabled, from the hardware.
pub fn running() -> bool {
    reg(0, O_TCR) & TCR_CEN != 0
}
