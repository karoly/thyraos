//! CPU clock measurement for the H7's Cortex-M cores. The arch stub
//! returns 0 ("no reference independent of the core"), but this part
//! has one: the RTC's 32.768 kHz crystal. Counting DWT cycles across a
//! run of RTC subsecond ticks measures the core against the crystal to
//! crystal accuracy (against LSI when the crystal is absent, so within
//! a few percent; still a measurement, not an assumption).

use core::ptr::{read_volatile, write_volatile};

use super::rtc;

const DEMCR: usize = 0xE000_EDFC;
const DWT_CTRL: usize = 0xE000_1000;
const DWT_CYCCNT: usize = 0xE000_1004;
const DWT_LAR: usize = 0xE000_1FB0;

fn cycles() -> u32 {
    unsafe { read_volatile(DWT_CYCCNT as *const u32) }
}

/// Measure this core's clock in Hz over a quarter second, or 0 when no
/// reference oscillator comes up.
pub fn measure_cpu_hz() -> u32 {
    // The RTC is the reference; bring it up if nothing did yet.
    if rtc::init().is_none() {
        return 0;
    }
    let Some((_, rate)) = rtc::subsecond_ref() else { return 0 };
    unsafe {
        write_volatile(DEMCR as *mut u32, read_volatile(DEMCR as *const u32) | (1 << 24)); // TRCENA
        // The M7's DWT sits behind a lock register; the M4's does not
        // and ignores the write.
        write_volatile(DWT_LAR as *mut u32, 0xC5AC_CE55);
        write_volatile(DWT_CTRL as *mut u32, read_volatile(DWT_CTRL as *const u32) | 1); // CYCCNTENA
    }

    let ticks_wanted = rate / 4; // a quarter second
    let mut last = match rtc::subsecond_ref() {
        Some((ssr, _)) => ssr,
        None => return 0,
    };
    // Synchronize to an edge first so the window starts tick-aligned.
    let mut deadline = 0u32;
    loop {
        let (ssr, _) = rtc::subsecond_ref().unwrap_or((last, rate));
        if ssr != last {
            last = ssr;
            break;
        }
        deadline += 1;
        if deadline > 50_000_000 {
            return 0; // reference not actually ticking
        }
    }
    let start = cycles();
    let mut ticks = 0u32;
    let mut spins = 0u32;
    while ticks < ticks_wanted {
        let (ssr, _) = rtc::subsecond_ref().unwrap_or((last, rate));
        if ssr != last {
            last = ssr;
            ticks += 1;
        }
        spins += 1;
        if spins > 500_000_000 {
            return 0;
        }
    }
    let elapsed = cycles().wrapping_sub(start);
    // elapsed cycles over (ticks_wanted / rate) seconds.
    ((elapsed as u64) * rate as u64 / ticks_wanted as u64) as u32
}
