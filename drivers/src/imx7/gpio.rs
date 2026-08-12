//! i.MX7D GPIO block: one bank of 32 pins, direct register drive.
//!
//! Only what the WiFi power rail needs today: direction and level on
//! a single pin. Input, interrupts and the port-level views can join
//! when a consumer exists.

use core::ptr::{read_volatile, write_volatile};

const DR: usize = 0x00; // data register
const GDIR: usize = 0x04; // direction, 1 = output
const PSR: usize = 0x08; // pad status (reads the pin)

/// One GPIO bank (GPIO1..GPIO7 on the i.MX7D, 64 KiB apart).
pub struct Gpio {
    base: usize,
}

impl Gpio {
    /// # Safety
    /// `base` must be the MMIO base of an i.MX7D GPIO bank, mapped as
    /// device memory, and this instance the only writer to its pins.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    /// Make `pin` an output without disturbing its current level.
    pub fn dir_output(&self, pin: u8) {
        unsafe {
            let v = read_volatile(self.reg(GDIR));
            write_volatile(self.reg(GDIR), v | 1 << pin);
        }
    }

    pub fn set(&self, pin: u8, high: bool) {
        unsafe {
            let v = read_volatile(self.reg(DR));
            let v = if high { v | 1 << pin } else { v & !(1 << pin) };
            write_volatile(self.reg(DR), v);
        }
    }

    /// The pin's sampled level (works for outputs too).
    pub fn read(&self, pin: u8) -> bool {
        unsafe { read_volatile(self.reg(PSR)) & (1 << pin) != 0 }
    }
}
