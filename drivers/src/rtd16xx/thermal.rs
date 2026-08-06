//! Realtek RTD1619B die temperature sensor.
//!
//! Spans two blocks: the sensor at `scpu_wrapper + 0xb00` and its status
//! latch at `scpu_wrapper + 0x604`. `STATUS0` is 19-bit signed fixed
//! point in units of 1/1024 °C.
//!
//! The configuration words below are RTD1619B-specific; the RTD1619
//! (non-B) values leave `STATUS0` reading zero.

use core::ptr::{read_volatile, write_volatile};

const CTRL0: usize = 0x00;
const CTRL1: usize = 0x04;
const CTRL2: usize = 0x08;
const STATUS0: usize = 0x40;
const STATUS1: usize = 0x44;

/// `TM2_SENSOR_CTRL3`, relative to the SCPU wrapper rather than to the
/// sensor.
const WRAPPER_SENSOR_CTRL3: usize = 0x604;
/// Releases the status latch.
const SENSOR_LATCH_OFF: u32 = 0xffff_fffe;

// Undocumented magic, from `rtd1619b_sensor_reset()` in
// drivers/thermal/realtek/sensor-rtd161x.c of the vendor kernel. Not
// re-derivable; do not "tidy" them.
const CTRL0_INIT: u32 = 0x0900_0000;
const CTRL1_INIT: u32 = 0x0036_4400;
const CTRL2_ASSERT: u32 = 0x0001_1194; // RSTB low
const CTRL2_RELEASE: u32 = 0x0003_1194; // RSTB high

/// Settle time after `configure` before `STATUS0` is valid.
pub const SETTLE_MS: u32 = 12;

/// Sign bit of the fixed-point reading in `STATUS0`.
const TEMP_SIGN_BIT: u32 = 18;

pub struct Thermal {
    sensor: usize,
    wrapper: usize,
}

impl Thermal {
    /// # Safety
    /// `sensor` must be the thermal-sensor block (`0x9801_db00` on the
    /// RTD1619B) and `wrapper` the SCPU wrapper syscon (`0x9801_d000`),
    /// both mapped as device memory.
    pub const unsafe fn new(sensor: usize, wrapper: usize) -> Self {
        Self { sensor, wrapper }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (self.sensor + off) as *mut u32
    }

    /// Load the configuration, pulse RSTB, release the status latch.
    /// Wait [`SETTLE_MS`] before reading. The caller does the waiting so
    /// this is usable before the scheduler runs.
    pub fn configure(&self) {
        unsafe {
            write_volatile(self.reg(CTRL0), CTRL0_INIT);
            write_volatile(self.reg(CTRL1), CTRL1_INIT);
            write_volatile(self.reg(CTRL2), CTRL2_ASSERT);
            write_volatile(self.reg(CTRL2), CTRL2_RELEASE);
            // Without this, STATUS0 stays latched at zero.
            write_volatile(
                (self.wrapper + WRAPPER_SENSOR_CTRL3) as *mut u32,
                SENSOR_LATCH_OFF,
            );
        }
    }

    /// Raw `STATUS0`/`STATUS1`, for diagnostics.
    pub fn status(&self) -> (u32, u32) {
        unsafe {
            (
                read_volatile(self.reg(STATUS0)),
                read_volatile(self.reg(STATUS1)),
            )
        }
    }

    /// Die temperature in millidegrees Celsius.
    pub fn read_millicelsius(&self) -> i32 {
        let raw = unsafe { read_volatile(self.reg(STATUS0)) };
        // Sign-extend the 19-bit field (vendor: sign_extend32(val, 18)).
        let signed = (0i64 - ((1i64 << TEMP_SIGN_BIT) & raw as i64)) | raw as i64;
        (signed * 1000 / 1024) as i32
    }
}
