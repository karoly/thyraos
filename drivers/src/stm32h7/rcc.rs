//! RCC peripheral-clock enables (the tiny slice of RCC that drivers need;
//! the clock *tree* stays with the platform's boot code).

use core::ptr::{read_volatile, write_volatile};

const RCC: usize = 0x5802_4400;

pub const AHB3ENR: usize = RCC + 0xD4;
pub const AHB1ENR: usize = RCC + 0xD8;
pub const AHB2ENR: usize = RCC + 0xDC;
pub const AHB4ENR: usize = RCC + 0xE0;
pub const APB1LENR: usize = RCC + 0xE8;
pub const APB2ENR: usize = RCC + 0xF0;
pub const APB4ENR: usize = RCC + 0xF4;

/// AHB3 peripheral reset (SDMMC1, QSPI, ...): pulse a bit to drop a
/// wedged IP back to its power-on state.
pub const AHB3RSTR: usize = RCC + 0x7C;

/// Pulse a peripheral reset bit.
pub fn reset(reg: usize, bit: u32) {
    unsafe {
        let r = reg as *mut u32;
        write_volatile(r, read_volatile(r) | (1 << bit));
        write_volatile(r, read_volatile(r) & !(1 << bit));
        let _ = read_volatile(r);
    }
}

/// Backup-domain control (LSE, RTC clock source), owned by the RTC driver.
pub const BDCR: usize = RCC + 0x70;
/// LSI control/status.
pub const CSR: usize = RCC + 0x74;
/// Reset status: which reset brought the system up (IWDG, POR, pin, …).
pub const RSR: usize = RCC + 0xD0;

/// Set an enable bit and read it back (the readback orders the enable
/// before the first peripheral register access).
pub fn enable(reg: usize, bit: u32) {
    unsafe {
        write_volatile(reg as *mut u32, read_volatile(reg as *const u32) | (1 << bit));
        let _ = read_volatile(reg as *const u32);
    }
}
