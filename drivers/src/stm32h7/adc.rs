//! ADC single conversions. Two instances matter here: ADC3 carries the
//! internal channels that need no wiring (die temperature ch 18,
//! VREFINT ch 19, VBAT/4 ch 17), ADC1 the external pads (PA4 =
//! INP18, PA5 = INP19, …). Temperature and VDDA use the factory
//! calibration data burned into system flash, so readings are real
//! degrees, not folklore.

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const ADC1: usize = 0x4002_2000;
const ADC12_COMMON: usize = 0x4002_2300;
const ADC3: usize = 0x5802_6000;
const ADC3_COMMON: usize = 0x5802_6300;

const ISR: usize = 0x00;
const CR: usize = 0x08;
const SMPR1: usize = 0x14;
const SMPR2: usize = 0x18;
const PCSEL: usize = 0x1C;
const SQR1: usize = 0x30;
const DR: usize = 0x40;
const CCR: usize = 0x08; // offset within the common block

const CR_ADEN: u32 = 1 << 0;
const CR_ADSTART: u32 = 1 << 2;
const CR_ADCAL: u32 = 1 << 31;
const CR_ADVREGEN: u32 = 1 << 28;
const ISR_ADRDY: u32 = 1 << 0;
const ISR_EOC: u32 = 1 << 2;

const CCR_VREFEN: u32 = 1 << 22;
const CCR_VSENSEEN: u32 = 1 << 23;
const CCR_VBATEN: u32 = 1 << 24;

/// Factory calibration (system flash, RM0399/datasheet):
/// raw temperature-sensor readings at 30 °C and 110 °C, and the raw
/// VREFINT reading at VDDA = 3.3 V — all acquired at 16-bit resolution.
const TS_CAL1: *const u16 = 0x1FF1_E820 as _;
const TS_CAL2: *const u16 = 0x1FF1_E840 as _;
const VREFINT_CAL: *const u16 = 0x1FF1_E860 as _;

pub const CH_VBAT: u8 = 17;
pub const CH_TEMP: u8 = 18;
pub const CH_VREFINT: u8 = 19;

pub struct Adc {
    adc: usize,
}

impl Adc {
    /// ADC3 with the internal paths (temperature, VREFINT, VBAT) enabled.
    pub fn new() -> Option<Adc> {
        rcc::enable(rcc::AHB4ENR, 24); // ADC3EN
        Adc::bring_up(ADC3, ADC3_COMMON, CCR_VREFEN | CCR_VSENSEEN | CCR_VBATEN)
    }

    /// ADC1 for external pads (INP18 = PA4, INP19 = PA5, …).
    pub fn adc1() -> Option<Adc> {
        rcc::enable(rcc::AHB1ENR, 5); // ADC12EN
        Adc::bring_up(ADC1, ADC12_COMMON, 0)
    }

    /// Out of deep power down, calibrate, enable. Kernel clock for every
    /// instance: per_ck (64 MHz HSI) / 8 via the common prescaler.
    fn bring_up(adc: usize, common: usize, paths: u32) -> Option<Adc> {
        unsafe {
            // Kernel clock mux: D3CCIPR.ADCSEL = per_ck (0b10); one mux
            // feeds adc_ker_ck for all three converters.
            const D3CCIPR: usize = 0x5802_4400 + 0x58;
            let v = read_volatile(D3CCIPR as *const u32) & !(0b11 << 16) | (0b10 << 16);
            write_volatile(D3CCIPR as *mut u32, v);
            // CKMODE async, PRESC /8 (bits 21:18 = 0b0100), internal paths.
            write_volatile((common + CCR) as *mut u32, (0b0100 << 18) | paths);

            // Regulator up (leave deep power down first).
            write_volatile((adc + CR) as *mut u32, 0); // DEEPPWD=0
            write_volatile((adc + CR) as *mut u32, CR_ADVREGEN);
            for _ in 0..10_000 {
                core::hint::spin_loop(); // t_ADCVREG_STUP
            }
            // Offset calibration.
            write_volatile((adc + CR) as *mut u32, CR_ADVREGEN | CR_ADCAL);
            if !wait_clear(adc + CR, CR_ADCAL) {
                return None;
            }
            // Enable.
            write_volatile((adc + ISR) as *mut u32, ISR_ADRDY);
            write_volatile((adc + CR) as *mut u32, CR_ADVREGEN | CR_ADEN);
            if !wait_set(adc + ISR, ISR_ADRDY) {
                return None;
            }
            // Slowest sampling everywhere: the internal channels are
            // high-Z and nothing here needs speed.
            write_volatile((adc + SMPR1) as *mut u32, 0x3FFF_FFFF);
            write_volatile((adc + SMPR2) as *mut u32, 0x3FFF_FFFF);
        }
        Some(Adc { adc })
    }

    /// One 16-bit conversion of `channel`.
    pub fn read(&mut self, channel: u8) -> Option<u16> {
        unsafe {
            // Channel preselection: RM0399 requires it for a channel to
            // convert at all.
            let pcsel = (self.adc + PCSEL) as *mut u32;
            write_volatile(pcsel, read_volatile(pcsel) | (1 << channel));
            write_volatile((self.adc + SQR1) as *mut u32, (channel as u32) << 6); // L=0, SQ1
            write_volatile((self.adc + ISR) as *mut u32, ISR_EOC);
            let cr = read_volatile((self.adc + CR) as *const u32);
            write_volatile((self.adc + CR) as *mut u32, cr | CR_ADSTART);
            if !wait_set(self.adc + ISR, ISR_EOC) {
                return None;
            }
            Some(read_volatile((self.adc + DR) as *const u32) as u16)
        }
    }

    /// Die temperature in milli-degrees C, via the factory two-point cal
    /// (meaningful on the [`Adc::new`] instance; the sensor is on ADC3).
    pub fn temperature_mc(&mut self) -> Option<i32> {
        let raw = self.read(CH_TEMP)? as i32;
        let (c1, c2) = unsafe { (read_volatile(TS_CAL1) as i32, read_volatile(TS_CAL2) as i32) };
        Some(30_000 + (110_000 - 30_000) * (raw - c1) / (c2 - c1))
    }

    /// Actual VDDA in millivolts, via the calibrated internal reference
    /// (ADC3 instance, like [`Adc::temperature_mc`]).
    pub fn vdda_mv(&mut self) -> Option<u32> {
        let raw = self.read(CH_VREFINT)? as u32;
        let cal = unsafe { read_volatile(VREFINT_CAL) } as u32;
        if raw == 0 {
            return None;
        }
        Some(3300 * cal / raw)
    }
}

fn wait_set(addr: usize, mask: u32) -> bool {
    for _ in 0..1_000_000 {
        if unsafe { read_volatile(addr as *const u32) } & mask != 0 {
            return true;
        }
    }
    false
}

fn wait_clear(addr: usize, mask: u32) -> bool {
    for _ in 0..1_000_000 {
        if unsafe { read_volatile(addr as *const u32) } & mask == 0 {
            return true;
        }
    }
    false
}
