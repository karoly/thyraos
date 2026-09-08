//! The windowed watchdog (UM11126 chapter 29), used here the way every
//! board's watchdog is used: armed once, fed by nobody, and allowed to
//! reset the part to prove that it can.
//!
//! Three things the manual insists on. The feed is 0xAA then 0x55 to
//! `FEED`, and any other access to the block between the two bytes is
//! itself a watchdog event (29.6.3), so interrupts are off around it.
//! `WDEN` alone starts nothing; the first valid feed does (29.6.3).
//! And once `WDEN`, `WDRESET` or `WDPROTECT` is set, software cannot
//! clear it (Table 581): there is no `wdg off` to offer. The clock is
//! the 1 MHz FRO through `WDTCLKDIV`, whose HALT bit is set at reset
//! (Table 105), divided by four inside the block (29.2), and accurate to
//! 15 %, which the frequency meter can say exactly.
//!
//! Why the part last reset is in the PMC's always-on register `AOREG1`
//! (13.4.13); the cause bits accumulate until written, so they are read
//! once at boot and cleared, and the answer to "why did it just reboot"
//! stays fresh.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use super::syscon;

const WWDT: usize = 0x4000_C000;
const MOD: usize = WWDT + 0x00;
const TC: usize = WWDT + 0x04;
const FEED: usize = WWDT + 0x08;
const TV: usize = WWDT + 0x0C;

const MOD_WDEN: u32 = 1 << 0;
const MOD_WDRESET: u32 = 1 << 1;
const MOD_WDTOF: u32 = 1 << 2;

const AOREG1: usize = 0x4002_0000 + 0x84;
/// The reset-cause bits of AOREG1, in bit order from 4: POR, pin,
/// brown-out, system (SYSRESETREQ), watchdog, software (the ROM's).
const AOREG1_CAUSES: u32 = 0x3F << 4;

/// The watchdog counter clock: the 1 MHz FRO undivided, then the
/// block's own divide by four.
const COUNT_HZ: u32 = 1_000_000 / 4;

static LAST_RESET: AtomicU32 = AtomicU32::new(u32::MAX);

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// The two-byte feed, with interrupts off as the manual asks.
fn feed() {
    thyra_kernel::sched::with_irqs_off(|_| {
        set(FEED, 0xAA);
        set(FEED, 0x55);
    });
}

/// Arm the watchdog to reset the part in `ms` milliseconds, then
/// service it never. False if `ms` does not fit the 24-bit counter
/// (67 seconds) or is below its 0xFF floor.
pub fn arm(ms: u32) -> bool {
    let counts = (ms as u64 * COUNT_HZ as u64 / 1000) as u32;
    if !(0xFF..=0xFF_FFFF).contains(&counts) {
        return false;
    }
    syscon::enable(syscon::WWDT);
    syscon::wdt_clock_run();
    set(TC, counts);
    set(MOD, MOD_WDEN | MOD_WDRESET);
    feed();
    true
}

/// Whether the watchdog is running, from `MOD.WDEN`.
pub fn armed() -> bool {
    reg(MOD) & MOD_WDEN != 0
}

/// `(current count, reload value)` in counter ticks of [`COUNT_HZ`].
pub fn count() -> (u32, u32) {
    (reg(TV) & 0xFF_FFFF, reg(TC) & 0xFF_FFFF)
}

/// Whether the block itself remembers timing out (`MOD.WDTOF`, which
/// survives the watchdog's own reset).
pub fn timed_out() -> bool {
    reg(MOD) & MOD_WDTOF != 0
}

/// Ticks of the watchdog counter per second.
pub fn count_hz() -> u32 {
    COUNT_HZ
}

/// Why the part came up, latched on the first call and cleared in the
/// register so the next reset writes a fresh answer. `(raw bits,
/// summary)`.
pub fn last_reset() -> (u32, &'static str) {
    let mut raw = LAST_RESET.load(Ordering::Relaxed);
    if raw == u32::MAX {
        raw = reg(AOREG1) & AOREG1_CAUSES;
        LAST_RESET.store(raw, Ordering::Relaxed);
        set(AOREG1, reg(AOREG1) & !AOREG1_CAUSES);
    }
    let name = if raw & (1 << 8) != 0 {
        "watchdog"
    } else if raw & (1 << 7) != 0 {
        "system reset request"
    } else if raw & (1 << 9) != 0 {
        "software (ROM)"
    } else if raw & (1 << 6) != 0 {
        "brown-out"
    } else if raw & (1 << 5) != 0 {
        "reset pin"
    } else if raw & (1 << 4) != 0 {
        "power-on"
    } else {
        "no cause recorded"
    };
    (raw, name)
}
