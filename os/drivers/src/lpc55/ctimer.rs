//! CTIMER0 as a free-running microsecond timebase.
//!
//! Five identical 32-bit timers (UM11126 chapter 24); this uses the
//! first as a plain counter. The functional clock is chosen per
//! instance in `CTIMERCLKSELn` (reset 7, no clock) and the prescaler
//! divides by `PR + 1`, so from the main clock a 1 MHz count is exact
//! when the main clock is a whole number of megahertz. The counter is
//! 32 bits and wraps silently after 71 minutes; nothing here extends
//! it, and nothing needs to, unlike the 16-bit slices elsewhere.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const CTIMER0: usize = 0x4000_8000;
const TCR: usize = CTIMER0 + 0x04;
const TC: usize = CTIMER0 + 0x08;
const PR: usize = CTIMER0 + 0x0C;
const MCR: usize = CTIMER0 + 0x14;
const CTCR: usize = CTIMER0 + 0x70;

const TCR_CEN: u32 = 1 << 0;
const TCR_CRST: u32 = 1 << 1;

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
