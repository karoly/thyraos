//! FCE — Flexible CRC Engine, kernel 0 (IEEE 802.3 CRC-32).
//!
//! Register offsets and the clock-gate bit come from the XMC4700 CMSIS
//! header (the gate lives in CGATCLR2, a different set from most
//! peripherals — missing it makes every result read back as zero).
//! Verified on silicon to produce the same CRC-32/MPEG-2 as the STM32
//! CRC unit, so both boards share one soft cross-check.

use core::ptr::{read_volatile, write_volatile};

use super::scu;

const FCE: usize = 0x5002_0000;
const CLC: usize = FCE + 0x00;

const KE0: usize = 0x5002_0020;
const IR: usize = KE0 + 0x00;
const RES: usize = KE0 + 0x04;
const CFG: usize = KE0 + 0x08;
const CRC_REG: usize = KE0 + 0x18;

pub struct Crc(());

impl Crc {
    pub fn new() -> Crc {
        scu::enable_set2(scu::PERIPH2_FCE);
        unsafe {
            write_volatile(CLC as *mut u32, 0); // DISR = 0: module enabled
            let _ = read_volatile(CLC as *const u32);
            write_volatile(CFG as *mut u32, 0); // no auto-check, no interrupts
        }
        Crc(())
    }

    /// Ethernet CRC-32 over `words` (fed little-endian, as stored).
    pub fn checksum(&mut self, words: &[u32]) -> u32 {
        unsafe {
            write_volatile(CRC_REG as *mut u32, 0xFFFF_FFFF); // seed
            for &w in words {
                write_volatile(IR as *mut u32, w);
            }
            read_volatile(RES as *const u32)
        }
    }
}
