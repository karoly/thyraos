//! Realtek RTD1619B ISO GPIO.
//!
//! 82 pins in three banks of 32. Each register holds one bit per pin,
//! indexed by `pin / 32` for the bank and `pin % 32` for the bit.
//!
//! `DIR` selects direction: 1 = output, 0 = input. Reading a pin uses
//! `DATO` when it is an output and `DATI` when it is an input.
//!
//! Interrupt, debounce and polarity registers exist but are not modelled;
//! input here is polled.

use core::ptr::{read_volatile, write_volatile};

/// Bank register offsets, from `rtd_iso_gpio_info` in the vendor
/// `drivers/gpio/gpio-rtd.c`. Index by `pin / 32`.
const DIR: [usize; 3] = [0x00, 0x18, 0x2c];
const DATO: [usize; 3] = [0x04, 0x1c, 0x30];
const DATI: [usize; 3] = [0x08, 0x20, 0x34];

/// Pins the controller provides.
pub const NUM_PINS: u32 = 82;

pub struct Gpio {
    base: usize,
}

impl Gpio {
    /// # Safety
    /// `base` must be the ISO GPIO register block (`iso + 0x100`, i.e.
    /// `0x9800_7100` on the RTD1619B), mapped as device memory.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn reg(&self, table: &[usize; 3], pin: u32) -> *mut u32 {
        (self.base + table[(pin / 32) as usize]) as *mut u32
    }

    fn mask(pin: u32) -> u32 {
        1 << (pin % 32)
    }

    /// Drive `pin` as an output, starting at `value`.
    ///
    /// The output level is set before the direction so the pin never
    /// briefly drives the wrong way.
    pub fn set_output(&self, pin: u32, value: bool) {
        if pin >= NUM_PINS {
            return;
        }
        self.write(pin, value);
        unsafe {
            let r = self.reg(&DIR, pin);
            write_volatile(r, read_volatile(r) | Self::mask(pin));
        }
    }

    /// Configure `pin` as an input.
    pub fn set_input(&self, pin: u32) {
        if pin >= NUM_PINS {
            return;
        }
        unsafe {
            let r = self.reg(&DIR, pin);
            write_volatile(r, read_volatile(r) & !Self::mask(pin));
        }
    }

    /// True if `pin` is configured as an output.
    pub fn is_output(&self, pin: u32) -> bool {
        pin < NUM_PINS && unsafe { read_volatile(self.reg(&DIR, pin)) } & Self::mask(pin) != 0
    }

    /// Set the output latch. Has no visible effect until the pin is an
    /// output.
    pub fn write(&self, pin: u32, value: bool) {
        if pin >= NUM_PINS {
            return;
        }
        unsafe {
            let r = self.reg(&DATO, pin);
            let v = read_volatile(r);
            write_volatile(r, if value { v | Self::mask(pin) } else { v & !Self::mask(pin) });
        }
    }

    /// Read `pin`: the output latch if it is an output, the pad otherwise.
    pub fn read(&self, pin: u32) -> bool {
        if pin >= NUM_PINS {
            return false;
        }
        let table = if self.is_output(pin) { &DATO } else { &DATI };
        unsafe { read_volatile(self.reg(table, pin)) & Self::mask(pin) != 0 }
    }

    /// Invert an output.
    pub fn toggle(&self, pin: u32) {
        self.write(pin, !self.read(pin));
    }
}
