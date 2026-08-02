//! Die temperature sensor (SCU_GENERAL DTS).
//!
//! Transfer function, from the XMC4700/XMC4800 datasheet (V1.1 §3.2.5,
//! Table 29):
//!
//! ```text
//! T_DTS [°C] = (DTSSTAT.RESULT - 605) / 2.05
//! ```
//!
//! valid with the calibration trims the same section specifies —
//! `DTSCON.BGTRIM = 0x8`, `DTSCON.REFTRIM = 0x4` — which `measure`
//! programs before converting. Accuracy per the datasheet: ±1 °C
//! linearity, ±6 °C offset (uncalibrated part).

use core::ptr::{read_volatile, write_volatile};

const SCU_GENERAL: usize = 0x5000_4000;
const DTSCON: usize = SCU_GENERAL + 0x8C;
const DTSSTAT: usize = SCU_GENERAL + 0x90;

const PWD: u32 = 1 << 0;
const START: u32 = 1 << 1;
const RDY: u32 = 1 << 14;
const BUSY: u32 = 1 << 15;

// Datasheet calibration trims the transfer function assumes.
const REFTRIM_POS: u32 = 17;
const BGTRIM_POS: u32 = 20;

/// One measurement: `(raw_code, milli_degrees_celsius)`, or None on
/// timeout.
pub fn measure() -> Option<(u32, i32)> {
    unsafe {
        // Program the datasheet trims and power the sensor up.
        write_volatile(
            DTSCON as *mut u32,
            (4 << REFTRIM_POS) | (8 << BGTRIM_POS),
        );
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
                // T = (raw - 605) / 2.05, computed in milli-degrees:
                // (raw - 605) * 1000 / 2.05 == (raw - 605) * 100_000 / 205.
                let milli_c = (raw as i32 - 605) * 100_000 / 205;
                return Some((raw, milli_c));
            }
        }
        None
    }
}
