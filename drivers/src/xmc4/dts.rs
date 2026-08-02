//! Die temperature sensor (SCU_GENERAL DTS).
//!
//! The raw result is a sensor code; Infineon's XMCLib exposes only the
//! raw value, and the XMC4700 datasheet's transfer function is
//! T[K] = RESULT / 1.0 with a device-specific offset. We report the raw
//! code plus the RM's nominal approximation, clearly labelled — unlike
//! the STM32's factory two-point calibration, this one is indicative.

use core::ptr::{read_volatile, write_volatile};

const SCU_GENERAL: usize = 0x5000_4000;
const DTSCON: usize = SCU_GENERAL + 0x8C;
const DTSSTAT: usize = SCU_GENERAL + 0x90;

const PWD: u32 = 1 << 0;
const START: u32 = 1 << 1;
const RDY: u32 = 1 << 14;
const BUSY: u32 = 1 << 15;

/// One measurement: `(raw_code, approx_celsius)`, or None on timeout.
pub fn measure() -> Option<(u32, i32)> {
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
                let raw = st & 0x3FF;
                // RM transfer function: T(°C) ≈ raw − 605 (nominal, no
                // per-device calibration available in the XMC4700).
                return Some((raw, raw as i32 - 605));
            }
        }
        None
    }
}
