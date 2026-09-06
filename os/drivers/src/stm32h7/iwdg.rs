//! IWDG1, the independent watchdog: LSI-clocked, and by design
//! unstoppable: once started, only [`feed`] postpones the reset. That
//! irreversibility *is* the feature (and the proof: stop feeding and the
//! SoC resets, with the cause latched in RCC's reset-status register).

use core::ptr::{read_volatile, write_volatile};

const IWDG1: usize = 0x5800_4800;
const KR: usize = IWDG1 + 0x00;
const PR: usize = IWDG1 + 0x04;
const RLR: usize = IWDG1 + 0x08;
const SR: usize = IWDG1 + 0x0C;

const KEY_FEED: u32 = 0xAAAA;
const KEY_ACCESS: u32 = 0x5555;
const KEY_START: u32 = 0xCCCC;

/// One watchdog tick at prescaler /256 on the ~32 kHz LSI.
const TICK_MS: u32 = 8;

/// Start IWDG1 with a timeout in milliseconds (max ≈ 32 s). Starting
/// forces LSI on in hardware; there is no stopping afterwards.
pub fn start(timeout_ms: u32) {
    unsafe {
        write_volatile(KR as *mut u32, KEY_START);
        write_volatile(KR as *mut u32, KEY_ACCESS);
        write_volatile(PR as *mut u32, 6); // /256
        write_volatile(RLR as *mut u32, (timeout_ms / TICK_MS).clamp(1, 0xFFF));
        // The prescaler/reload update needs a few LSI cycles to land.
        for _ in 0..1_000_000 {
            if read_volatile(SR as *const u32) == 0 {
                break;
            }
        }
        write_volatile(KR as *mut u32, KEY_FEED);
    }
}

/// Reload the counter, the "kick". Miss the timeout and the SoC resets.
pub fn feed() {
    unsafe { write_volatile(KR as *mut u32, KEY_FEED) };
}
