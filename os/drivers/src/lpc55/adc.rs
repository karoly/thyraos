//! The 16-bit ADC (UM11126 chapter 38), enough for a reading of an
//! external channel, the supply, and the die temperature.
//!
//! The block is command-driven: a command (`CMDLn`, `CMDHn`) says which
//! channel, what kind of sample and how many to average; a trigger
//! (`TCTRLn`) names a command; `SWTRIG` fires a trigger; results land
//! in `RESFIFO0` with a VALID bit. Before any of that: the AHB clock
//! and the functional clock (`ADCCLKSEL`, `ADCCLKDIV` un-halted, at
//! most 24 MHz), the analog side powered (`PDRUNCFG0` GPADC, LDOGPADC
//! and, for the sensor, TEMPSENS clear; AUXBIAS clear and the 1 V
//! reference enabled in `ANACTRL.AUX_BIAS`), a reset of the block and
//! its FIFOs, the power-up delay, and then the enable (38.7.1.1). The
//! calibration is NXP's own sequence: `CTRL.CALOFS` until `STAT.CAL_RDY`
//! for the offset, then `CTRL.CAL_REQ` and the two `GCC` gain words
//! turned into `GCR` gain corrections (38.7.5.3; `fsl_lpadc.c`).
//!
//! The temperature sensor is channel 26 in differential mode with
//! the manual's recipe (38.7.6): 128 averages, the longest sample
//! time, four conversions of which the last two are Vbe1 and Vbe8,
//! and the revision 1B constants from NXP's feature header. The
//! manual's own accuracy claim is 4 degrees.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const ADC: usize = 0x400A_0000;
const CTRL: usize = ADC + 0x10;
const STAT: usize = ADC + 0x14;
const CFG: usize = ADC + 0x20;
const SWTRIG: usize = ADC + 0x34;
const OFSTRIM: usize = ADC + 0x40;
const TCTRL0: usize = ADC + 0xA0;
const GCC0: usize = ADC + 0xF0;
const GCR0: usize = ADC + 0xF8;
const CMDL1: usize = ADC + 0x100;
const CMDH1: usize = ADC + 0x104;
const RESFIFO0: usize = ADC + 0x300;

const CTRL_ADC_EN: u32 = 1 << 0;
const CTRL_RST: u32 = 1 << 1;
const CTRL_CAL_REQ: u32 = 1 << 3;
const CTRL_CALOFS: u32 = 1 << 4;
const CTRL_RSTFIFO0: u32 = 1 << 8;
const CTRL_RSTFIFO1: u32 = 1 << 9;
const CTRL_CAL_AVGS_SHIFT: u32 = 16;
const STAT_CAL_RDY: u32 = 1 << 10;
const CFG_REFSEL_SHIFT: u32 = 6;
const CFG_PUDLY_SHIFT: u32 = 16;
const CFG_PWREN: u32 = 1 << 28;
const TCTRL_TCMD_SHIFT: u32 = 24;
const CMDL_CTYPE_SHIFT: u32 = 5;
const CMDL_MODE_HIGH: u32 = 1 << 7;
const CMDH_STS_SHIFT: u32 = 8;
const CMDH_AVGS_SHIFT: u32 = 12;
const CMDH_LOOP_SHIFT: u32 = 16;
const RESFIFO_VALID: u32 = 1 << 31;
const GCC_RDY: u32 = 1 << 24;
const GCR_RDY: u32 = 1 << 24;

const PMC: usize = 0x4002_0000;
const PDRUNCFGCLR0: usize = PMC + 0xC8;
const PDEN_TEMPSENS: u32 = 1 << 14;
const PDEN_GPADC: u32 = 1 << 15;
const PDEN_LDOGPADC: u32 = 1 << 19;
const PDEN_AUXBIAS: u32 = 1 << 19;
const ANACTRL_AUX_BIAS: usize = 0x4001_3000 + 0xB4;
const AUX_BIAS_VREF1VENABLE: u32 = 1 << 1;

/// The internal channels (UM11126 Table 712).
pub const CH_VDDA: u32 = 12;
pub const CH_BANDGAP: u32 = 13;
pub const CH_TEMP: u32 = 26;

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn spin(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..2_000_000u32 {
        if f() {
            return true;
        }
    }
    false
}

/// Bring the ADC up on FRO 96 MHz divided by `div` (16 for the
/// temperature sensor's 6 MHz, 4 for everything else at 24 MHz), power
/// its analog side, and calibrate it. False if the calibration never
/// reports ready.
pub fn init(div: u32) -> bool {
    syscon::enable(syscon::ANALOG_CTRL);
    set(PDRUNCFGCLR0, PDEN_GPADC | PDEN_LDOGPADC | PDEN_TEMPSENS | PDEN_AUXBIAS);
    set(ANACTRL_AUX_BIAS, reg(ANACTRL_AUX_BIAS) | AUX_BIAS_VREF1VENABLE);
    syscon::adc_clock(div);
    syscon::enable(syscon::ADC);

    set(CTRL, CTRL_RST);
    set(CTRL, 0);
    set(CTRL, CTRL_RSTFIFO0 | CTRL_RSTFIFO1);
    // 128 averages for the calibration; the reference is option 2 as
    // NXP's own configuration of this board has it; PWREN with the
    // power-up delay first, as 38.7.1.1 asks.
    set(CTRL, 7 << CTRL_CAL_AVGS_SHIFT);
    set(CFG, (0x80 << CFG_PUDLY_SHIFT) | (1 << CFG_REFSEL_SHIFT));
    set(CFG, reg(CFG) | CFG_PWREN);
    set(CTRL, reg(CTRL) | CTRL_ADC_EN);

    // Offset, then gain.
    set(CTRL, reg(CTRL) | CTRL_CALOFS);
    if !spin(|| reg(STAT) & STAT_CAL_RDY != 0) {
        return false;
    }
    set(CTRL, reg(CTRL) | CTRL_CAL_REQ);
    if !spin(|| reg(GCC0) & GCC_RDY != 0 && reg(GCC0 + 4) & GCC_RDY != 0) {
        return false;
    }
    for side in 0..2 {
        let gcc = (reg(GCC0 + side * 4) & 0xFFFF) as i64;
        let gcc = if gcc & 0x8000 != 0 { gcc - 0x10000 } else { gcc };
        // gain = 131072 / (131072 - gcc); GCALR holds gain - 1 as a
        // 16-bit fraction.
        let frac = (gcc * 65536) / (131072 - gcc);
        set(GCR0 + side * 4, (frac as u32 & 0xFFFF) | GCR_RDY);
    }
    true
}

/// The raw offset trims, for the status line.
pub fn offset_trim() -> (u32, u32) {
    let v = reg(OFSTRIM);
    (v & 0x1F, (v >> 16) & 0x1F)
}

/// One single-ended 16-bit conversion of `channel`, averaged 128
/// times, as the FIFO's 16-bit result; `None` on a conversion that
/// never lands.
pub fn read(channel: u32) -> Option<u32> {
    set(CTRL, reg(CTRL) | CTRL_RSTFIFO0);
    set(CMDL1, (channel & 0x1F) | CMDL_MODE_HIGH);
    set(CMDH1, (7 << CMDH_STS_SHIFT) | (7 << CMDH_AVGS_SHIFT));
    set(TCTRL0, 1 << TCTRL_TCMD_SHIFT);
    set(SWTRIG, 1);
    let mut out = None;
    spin(|| {
        let r = reg(RESFIFO0);
        if r & RESFIFO_VALID != 0 {
            out = Some(r & 0xFFFF);
            true
        } else {
            false
        }
    });
    out
}

/// The die temperature in milli-degrees Celsius, by the manual's
/// formula with the revision 1B constants (A 804, B 280, alpha 8.5).
pub fn temperature_milli_c() -> Option<i32> {
    set(CTRL, reg(CTRL) | CTRL_RSTFIFO0);
    // Differential, 16-bit, 128 averages, the longest sample time,
    // four conversions in a row.
    set(CMDL1, CH_TEMP | (2 << CMDL_CTYPE_SHIFT) | CMDL_MODE_HIGH);
    set(CMDH1, (7 << CMDH_STS_SHIFT) | (7 << CMDH_AVGS_SHIFT) | (3 << CMDH_LOOP_SHIFT));
    set(TCTRL0, 1 << TCTRL_TCMD_SHIFT);
    set(SWTRIG, 1);
    let mut results = [0u32; 4];
    for r in results.iter_mut() {
        let mut got = None;
        spin(|| {
            let v = reg(RESFIFO0);
            if v & RESFIFO_VALID != 0 {
                got = Some(v & 0xFFFF);
                true
            } else {
                false
            }
        });
        *r = got?;
    }
    // The first two are discarded, then Vbe1 and Vbe8 (NXP's example,
    // TEMP_SENS_BUFFER_SIZE 4).
    let (vbe1, vbe8) = (results[2] as i64, results[3] as i64);
    // T = A * (alpha * (Vbe8 - Vbe1) / (Vbe8 + alpha * (Vbe8 - Vbe1))) - B,
    // in thousandths with alpha as 85/10.
    let d = vbe8 - vbe1;
    let num = 804_000 * 85 * d;
    let den = 10 * vbe8 + 85 * d;
    if den == 0 {
        return None;
    }
    Some((num / den - 280_000) as i32)
}
