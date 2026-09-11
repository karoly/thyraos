//! Reset and clock control: the enable bits, and nothing else.
//!
//! Register offsets and bit positions are ST's own, from the CMSIS
//! device header for the part.

use core::ptr::{read_volatile, write_volatile};

pub const BASE: usize = 0x4002_1000;

/// Peripheral clock enables, by bus.
pub const IOPENR: usize = 0x2C;
pub const AHBENR: usize = 0x30;
pub const APB2ENR: usize = 0x34;
pub const APB1ENR: usize = 0x38;

/// Turn on one peripheral's clock. A peripheral whose clock is off
/// reads back as zeros and swallows writes, which is the most common
/// way a first driver appears to do nothing at all.
pub fn enable(reg: usize, bit: u32) {
    unsafe {
        let addr = (BASE + reg) as *mut u32;
        write_volatile(addr, read_volatile(addr) | (1 << bit));
        // The reference manual requires a read back before the
        // peripheral is used: the write posts, and an access that
        // overtakes it lands on a peripheral that is still off.
        let _ = read_volatile(addr);
    }
}

/// `RCC_IOPENR` bit for GPIO port index 0 = A, 1 = B, 2 = C, and so on:
/// the bits are port-ordered, so the index IS the bit.
pub const fn iop_bit(port_index: u8) -> u32 {
    port_index as u32
}

/// `RCC_APB1ENR_USART2EN`.
pub const USART2EN: u32 = 17;
/// `RCC_APB2ENR_USART1EN`.
pub const USART1EN: u32 = 14;
/// `RCC_APB2ENR_SPI1EN`.
pub const SPI1EN: u32 = 12;
