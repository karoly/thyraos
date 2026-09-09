//! The windowed watchdog, `WWDT0` at 0x4001_6000 (header), used here the
//! way every board's watchdog is used: armed once, fed by nobody, and
//! allowed to reset the part to prove that it can.
//!
//! The block is the LPC one: `MOD`, `TC`, `FEED`, `TV`, `WARNINT`,
//! `WINDOW`. The feed is 0xAA then 0x55 to `FEED` with interrupts off
//! around it; `WDEN` alone starts nothing, the first feed does; and
//! once `WDEN` or `WDRESET` is set software cannot clear it, so there
//! is no `wdg off`. Its clock is the 1 MHz clock through `WDT0CLKDIV`
//! (SYSCON 0x38C, halted at reset; NXP's `CLOCK_GetWdtClkFreq` names
//! no other source), divided by four inside the block as on the LPC.
//! That the 1 MHz clock is itself on is `CLOCK_CTRL.FRO1MHZ_CLK_ENA`.
//!
//! Why the part last reset is the CMC's sticky `SSRS` (0x4004_8088,
//! header), whose bits accumulate until written back, so they are
//! read once at boot and cleared, and "why did it just reboot" stays
//! fresh.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use super::syscon;

const WWDT: usize = 0x4001_6000;
const MOD: usize = WWDT + 0x00;
const TC: usize = WWDT + 0x04;
const FEED: usize = WWDT + 0x08;
const TV: usize = WWDT + 0x0C;

const MOD_WDEN: u32 = 1 << 0;
const MOD_WDRESET: u32 = 1 << 1;
const MOD_WDTOF: u32 = 1 << 2;

const CMC_SSRS: usize = 0x4004_8088;

/// The watchdog counts the 1 MHz clock divided by four.
const COUNT_HZ: u32 = 1_000_000 / 4;

static LAST_RESET: AtomicU32 = AtomicU32::new(u32::MAX);

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn feed() {
    let flags = thyra_arch_irq_save();
    set(FEED, 0xAA);
    set(FEED, 0x55);
    thyra_arch_irq_restore(flags);
}

// PRIMASK around the feed, without a dependency on the arch crate.
fn thyra_arch_irq_save() -> u32 {
    let primask: u32;
    unsafe { core::arch::asm!("mrs {0}, primask", "cpsid i", out(reg) primask) };
    primask
}

fn thyra_arch_irq_restore(primask: u32) {
    unsafe { core::arch::asm!("msr primask, {}", in(reg) primask) };
}

/// Arm the watchdog to reset the part in `ms` milliseconds, then
/// service it never. False if `ms` does not fit the 24-bit counter
/// (67 seconds) or is below its 0xFF floor.
pub fn arm(ms: u32) -> bool {
    let counts = (ms as u64 * COUNT_HZ as u64 / 1000) as u32;
    if !(0xFF..=0xFF_FFFF).contains(&counts) {
        return false;
    }
    syscon::enable(syscon::WWDT0);
    syscon::wdt_clock_run();
    set(TC, counts);
    set(MOD, MOD_WDEN | MOD_WDRESET);
    feed();
    true
}

/// Whether the watchdog is running, from `MOD.WDEN`.
pub fn armed() -> bool {
    syscon::enable(syscon::WWDT0);
    reg(MOD) & MOD_WDEN != 0
}

/// `(current count, reload value)` in counter ticks of [`count_hz`].
pub fn count() -> (u32, u32) {
    (reg(TV) & 0xFF_FFFF, reg(TC) & 0xFF_FFFF)
}

/// Whether the block itself remembers timing out (`MOD.WDTOF`).
pub fn timed_out() -> bool {
    syscon::enable(syscon::WWDT0);
    reg(MOD) & MOD_WDTOF != 0
}

/// Ticks of the watchdog counter per second.
pub fn count_hz() -> u32 {
    COUNT_HZ
}

/// Why the part came up, latched on the first call and cleared in the
/// register so the next reset writes a fresh answer. `(raw bits,
/// summary)`; the bits are `CMC SRS` ones (header): POR 1, VD 2, WARM
/// 4, FATAL 5, PIN 8, DAP 9, WWDT0 13, SW 14, LOCKUP 15, CPU1 16, VBAT
/// 24, WWDT1 25, CDOG0 26, CDOG1 27, JTAG 28, SECVIO 30, TAMPER 31.
pub fn last_reset() -> (u32, &'static str) {
    let mut raw = LAST_RESET.load(Ordering::Relaxed);
    if raw == u32::MAX {
        raw = reg(CMC_SSRS);
        LAST_RESET.store(raw, Ordering::Relaxed);
        set(CMC_SSRS, raw);
    }
    let name = if raw & (1 << 13) != 0 {
        "watchdog"
    } else if raw & (1 << 26) != 0 || raw & (1 << 27) != 0 {
        "code watchdog"
    } else if raw & (1 << 14) != 0 {
        "system reset request"
    } else if raw & (1 << 15) != 0 {
        "core lockup"
    } else if raw & (1 << 9) != 0 || raw & (1 << 28) != 0 {
        "debugger"
    } else if raw & (1 << 8) != 0 {
        "reset pin"
    } else if raw & (1 << 2) != 0 {
        "voltage detect"
    } else if raw & (1 << 1) != 0 {
        "power-on"
    } else if raw & (1 << 4) != 0 {
        "warm reset"
    } else if raw == 0 {
        "none recorded (read and cleared earlier this boot)"
    } else {
        "other"
    };
    (raw, name)
}
