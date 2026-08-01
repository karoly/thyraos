//! True random number generator (needs the HSI48 kernel clock).

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const RCC_CR: usize = 0x5802_4400;
const HSI48ON: u32 = 1 << 12;
const HSI48RDY: u32 = 1 << 13;

const RNG_BASE: usize = 0x4802_1800;
const CR: usize = RNG_BASE + 0x00;
const SR: usize = RNG_BASE + 0x04;
const DR: usize = RNG_BASE + 0x08;
const CR_RNGEN: u32 = 1 << 2;
const SR_DRDY: u32 = 1 << 0;

pub struct Rng(());

impl Rng {
    pub fn new() -> Rng {
        unsafe {
            // HSI48 is the default RNG kernel clock (D2CCIP2R reset mux).
            write_volatile(RCC_CR as *mut u32, read_volatile(RCC_CR as *const u32) | HSI48ON);
            while read_volatile(RCC_CR as *const u32) & HSI48RDY == 0 {}
        }
        rcc::enable(rcc::AHB2ENR, 6); // RNGEN
        unsafe { write_volatile(CR as *mut u32, CR_RNGEN) };
        Rng(())
    }
}

impl Default for Rng {
    fn default() -> Self {
        Self::new()
    }
}

impl thyra_hal::Rng for Rng {
    fn next_u32(&mut self) -> u32 {
        unsafe {
            while read_volatile(SR as *const u32) & SR_DRDY == 0 {}
            read_volatile(DR as *const u32)
        }
    }
}
