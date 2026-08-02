//! CRC unit (CRC-32/MPEG-2 flavor at reset: poly 0x04C11DB7, init
//! 0xFFFFFFFF, no reflection).

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const CRC_BASE: usize = 0x5802_4C00;
const DR: usize = CRC_BASE + 0x00;
const CTRL: usize = CRC_BASE + 0x08;

pub struct Crc(());

impl Crc {
    pub fn new() -> Crc {
        rcc::enable(rcc::AHB4ENR, 19); // CRCEN
        Crc(())
    }

    /// CRC-32 of `words` (whole 32-bit words; resets before computing).
    pub fn checksum(&mut self, words: &[u32]) -> u32 {
        unsafe {
            write_volatile(CTRL as *mut u32, 1); // RESET
            for &w in words {
                write_volatile(DR as *mut u32, w);
            }
            read_volatile(DR as *const u32)
        }
    }
}
