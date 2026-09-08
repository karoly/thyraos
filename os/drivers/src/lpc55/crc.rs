//! The CRC engine (UM11126 chapter 45): three polynomials, optional bit
//! reversal and complement on the way in and out, a seed, and a data
//! register that takes bytes, halfwords or words.
//!
//! The setups the manual lists (45.7) reproduce the standard results:
//! CRC-CCITT is MODE 0 with seed 0xFFFF, CRC-16 is MODE 0x15 with seed
//! 0, CRC-32 is MODE 0x36 with seed 0xFFFF_FFFF. The last is the IEEE
//! 802.3 CRC-32 the other boards' engines are checked against with
//! the same test vector, once the words are fed as words: the engine
//! takes a 32-bit write as four byte cycles, low byte first.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const CRC: usize = 0x4009_5000;
const MODE: usize = CRC + 0x00;
const SEED: usize = CRC + 0x04;
const SUM: usize = CRC + 0x08;
const WR_DATA: usize = CRC + 0x08;

/// The manual's CRC-32 setup: polynomial 0x04C11DB7, input and output
/// bit-reversed and the output complemented (45.7): the IEEE 802.3
/// CRC-32 of a byte stream.
const MODE_CRC32: u32 = 0x36;
/// The same polynomial with no reversal and no complement, which over
/// words fed high byte first is CRC-32/MPEG-2: what the STM32 and XMC
/// engines compute, and what the cross-board test vector expects.
const MODE_CRC32_MPEG2: u32 = 0x02;

pub struct Crc;

impl Crc {
    pub fn new() -> Crc {
        syscon::enable(syscon::CRC);
        Crc
    }

    /// The IEEE CRC-32 of `words`, each fed low byte first.
    pub fn crc32(&mut self, words: &[u32]) -> u32 {
        unsafe {
            write_volatile(MODE as *mut u32, MODE_CRC32);
            write_volatile(SEED as *mut u32, 0xFFFF_FFFF);
            for &w in words {
                write_volatile(WR_DATA as *mut u32, w);
            }
            read_volatile(SUM as *const u32)
        }
    }

    /// CRC-32/MPEG-2 of `words`, each fed high byte first: the sum the
    /// other boards' engines give for the same words.
    pub fn crc32_mpeg2(&mut self, words: &[u32]) -> u32 {
        unsafe {
            write_volatile(MODE as *mut u32, MODE_CRC32_MPEG2);
            write_volatile(SEED as *mut u32, 0xFFFF_FFFF);
            for &w in words {
                for b in w.to_be_bytes() {
                    write_volatile(WR_DATA as *mut u8, b);
                }
            }
            read_volatile(SUM as *const u32)
        }
    }

    /// The same CRC-32 over bytes.
    pub fn crc32_bytes(&mut self, bytes: &[u8]) -> u32 {
        unsafe {
            write_volatile(MODE as *mut u32, MODE_CRC32);
            write_volatile(SEED as *mut u32, 0xFFFF_FFFF);
            for &b in bytes {
                write_volatile(WR_DATA as *mut u8, b);
            }
            read_volatile(SUM as *const u32)
        }
    }
}

impl Default for Crc {
    fn default() -> Self {
        Self::new()
    }
}
