//! HSEM: 32 hardware semaphores arbitrating the two cores without any
//! shared-RAM protocol. One driver serves both images: the core
//! identifies itself at runtime from CPUID (CM7 = master 3, CM4 =
//! master 1, per RM0399), so nothing here needs a per-image feature.
//!
//! This is the 1-step ("fast") lock with procid 0: reading a
//! semaphore's RLR attempts the take and reports the result in the
//! same access, atomic by construction; no retry loop in software.

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const HSEM: usize = 0x5802_6400;
const RLR: usize = HSEM + 0x80;

const LOCK: u32 = 1 << 31;

pub const COUNT: usize = 32;

/// This core's HSEM master id, from the CPUID part number.
fn core_id() -> u32 {
    let cpuid = unsafe { read_volatile(0xE000_ED00 as *const u32) };
    if (cpuid >> 4) & 0xFFF == 0xC27 { 3 } else { 1 }
}

fn enable_clock() {
    rcc::enable(rcc::AHB4ENR, 25); // HSEMEN
}

/// One-shot take of semaphore `sem`; true if this core now holds it.
pub fn try_take(sem: usize) -> bool {
    enable_clock();
    let got = unsafe { read_volatile((RLR + 4 * sem) as *const u32) };
    got == (LOCK | (core_id() << 8))
}

/// Release `sem` (a no-op in hardware unless this core holds it; the
/// write must match the stored core id).
pub fn release(sem: usize) {
    enable_clock();
    unsafe { write_volatile((HSEM + 4 * sem) as *mut u32, core_id() << 8) };
}

/// Who holds `sem`? `None` if free, else the holder's master id
/// (3 = CM7, 1 = CM4).
pub fn holder(sem: usize) -> Option<u32> {
    enable_clock();
    let r = unsafe { read_volatile((HSEM + 4 * sem) as *const u32) };
    (r & LOCK != 0).then_some((r >> 8) & 0xFF)
}

/// This core's name for a master id, for reporting.
pub fn master_name(id: u32) -> &'static str {
    match id {
        3 => "CM7",
        1 => "CM4",
        _ => "?",
    }
}

/// The name of the core running this code.
pub fn self_name() -> &'static str {
    master_name(core_id())
}
