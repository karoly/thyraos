//! Die temperature sensor (SCU_GENERAL DTS).
//!
//! Returns the raw sensor code only. Unlike the STM32H745 (which has a
//! factory two-point calibration in system flash), Infineon publishes no
//! transfer function for this part — XMCLib exposes only the raw value
//! plus a calibration API for values the device does not ship with. The
//! code is still useful as a *relative* signal: warm the chip and watch
//! it move. Reporting a fabricated Celsius number would be worse than
//! reporting none.

use core::ptr::{read_volatile, write_volatile};

const SCU_GENERAL: usize = 0x5000_4000;
const DTSCON: usize = SCU_GENERAL + 0x8C;
const DTSSTAT: usize = SCU_GENERAL + 0x90;

const PWD: u32 = 1 << 0;
const START: u32 = 1 << 1;
const RDY: u32 = 1 << 14;
const BUSY: u32 = 1 << 15;

/// One measurement: the raw sensor code, or None on timeout.
pub fn measure() -> Option<u32> {
    unsafe {
        // Power up the sensor and kick a conversion.
        let con = read_volatile(DTSCON as *const u32);
        write_volatile(DTSCON as *mut u32, con & !PWD);
        for _ in 0..100_000 {
            core::hint::spin_loop();
        }
        let con = read_volatile(DTSCON as *const u32);
        write_volatile(DTSCON as *mut u32, con | START);

        for _ in 0..5_000_000 {
            let st = read_volatile(DTSSTAT as *const u32);
            if st & BUSY == 0 && st & RDY != 0 {
                return Some(st & 0x3FF);
            }
        }
        None
    }
}
