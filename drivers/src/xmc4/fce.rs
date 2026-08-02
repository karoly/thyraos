//! FCE — Flexible CRC Engine. Kernel 0 is IEEE 802.3 CRC-32
//! (poly 0x04C11DB7), matching the STM32 CRC unit's default so the same
//! shell cross-check works on both boards.

use core::ptr::{read_volatile, write_volatile};

const FCE_KE0: usize = 0x5002_0020;
const IR: usize = FCE_KE0 + 0x08; // input register
const RES: usize = FCE_KE0 + 0x0C; // result
const CFG: usize = FCE_KE0 + 0x10;
const CRC: usize = FCE_KE0 + 0x18; // seed / current value

pub struct Crc(());

impl Crc {
    pub fn new() -> Crc {
        // FCE sits on the same clock domain as the CPU and needs no gate
        // clearing on the XMC4700 (CGATCLR bit is in set 1, default on).
        unsafe { write_volatile(CFG as *mut u32, 0) };
        Crc(())
    }

    /// CRC-32 of `words`, MSB-first, seed 0xFFFF_FFFF.
    pub fn checksum(&mut self, words: &[u32]) -> u32 {
        unsafe {
            write_volatile(CRC as *mut u32, 0xFFFF_FFFF);
            for &w in words {
                // The FCE consumes little-endian words; feed big-endian to
                // match the STM32 unit's bit ordering.
                write_volatile(IR as *mut u32, w.swap_bytes());
            }
            read_volatile(RES as *const u32).swap_bytes()
        }
    }
}
