//! ADC0, the 16-bit LPADC at 0x4010_D000 (header): a reading of an
//! external channel, and the die temperature.
//!
//! The block is the one the LPC55S69 has, command-driven: a command
//! (`CMDLn`, `CMDHn`) says which channel, what kind of sample and how
//! many to average; a trigger (`TCTRLn`) names a command; `SWTRIG`
//! fires it; results land in `RESFIFO0` with a VALID bit. The
//! calibration is NXP's sequence (`fsl_lpadc.c`): `CTRL.CALOFS` until
//! `STAT.CAL_RDY` for the offset, then `CTRL.CAL_REQ` and the two `GCC`
//! gain words turned into `GCR` gain corrections.
//!
//! What is MCX-specific: the functional clock is `ADC0CLKSEL` (SYSCON
//! 0x2A4: 1 PLL0, 2 FRO_HF, 3 FRO12M) through `ADC0CLKDIV` (0x394), and
//! the reference is `CFG.REFSEL` code 2 (NXP's "alt 3"): the VREFH
//! pin, which the datasheet allows from 0.99 V up to VDD_ANA and this
//! board ties to the 3.3 V analog supply, the choice of NXP's plain
//! ADC example. Code 1, the on-chip VREF block's output that NXP's
//! temperature example uses, gave an unstable and wrong sensor pair
//! here (MEASURED: 1623/1686 then 2088/3934 against 864/933 on the
//! pin); bringing that block up properly is a later phase. The VREF
//! block's bandgap is still switched on through the SPC's
//! `ACTIVE_CFG1` bit 0 (NXP's `kSPC_controlVref`, an inference from
//! the API reference) and `CSR.LPBGEN`, as the plain example does.
//!
//! The temperature sensor is channel 26 in differential mode, two
//! conversions per trigger (this part's buffer size, NXP's feature
//! header), Vbe1 then Vbe8, and the constants A 783, B 297, alpha
//! 9.63 from the same header: T = A * alpha * (Vbe8 - Vbe1) / (Vbe8 +
//! alpha * (Vbe8 - Vbe1)) - B.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const ADC: usize = 0x4010_D000;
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
const CTRL_CAL_AVGS_SHIFT: u32 = 16;
const STAT_CAL_RDY: u32 = 1 << 10;
const CFG_PWRSEL_SHIFT: u32 = 4;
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
/// `REFSEL` code for the VREFH pin (NXP's alt 3).
const REFSEL_VREFH: u32 = 2;
/// `PWRSEL` code 3, NXP's alt 4, the highest power level.
const PWRSEL_ALT4: u32 = 3;

const VREF: usize = 0x4011_1000;
const VREF_CSR: usize = VREF + 0x08;
const CSR_LPBGEN: u32 = 1 << 1;
const SPC_ACTIVE_CFG1: usize = 0x4004_5104;
const SPC_CONTROL_VREF: u32 = 1 << 0;

/// The temperature sensor's channel.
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

/// The VREF block's bandgap on, as NXP's plain example leaves it.
fn vref_bandgap_on() {
    set(SPC_ACTIVE_CFG1, reg(SPC_ACTIVE_CFG1) | SPC_CONTROL_VREF);
    syscon::enable(syscon::VREF);
    set(VREF_CSR, reg(VREF_CSR) | CSR_LPBGEN);
}

/// Bring the ADC up on FRO_HF divided by `div`, its reference the
/// VREFH pin, and calibrate it, once per boot. False if the
/// calibration never reports ready.
pub fn init(div: u32) -> bool {
    if INITED.load(core::sync::atomic::Ordering::Acquire) {
        return true;
    }
    vref_bandgap_on();
    syscon::adc_clock(div);
    syscon::enable(syscon::ADC0);

    set(CTRL, CTRL_RST);
    set(CTRL, 0);
    set(CTRL, CTRL_RSTFIFO0);
    set(CTRL, 7 << CTRL_CAL_AVGS_SHIFT);
    set(
        CFG,
        (0x80 << CFG_PUDLY_SHIFT) | (REFSEL_VREFH << CFG_REFSEL_SHIFT) | (PWRSEL_ALT4 << CFG_PWRSEL_SHIFT),
    );
    set(CFG, reg(CFG) | CFG_PWREN);
    set(CTRL, reg(CTRL) | CTRL_ADC_EN);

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
    INITED.store(true, core::sync::atomic::Ordering::Release);
    true
}

static INITED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The raw offset trims, for the status line.
pub fn offset_trim() -> (u32, u32) {
    let v = reg(OFSTRIM);
    (v & 0x1F, (v >> 16) & 0x1F)
}

fn next_result() -> Option<u32> {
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

/// One single-ended 16-bit conversion of `channel`, averaged 128
/// times, as the FIFO's 16-bit result; `None` on a conversion that
/// never lands.
pub fn read(channel: u32) -> Option<u32> {
    set(CTRL, reg(CTRL) | CTRL_RSTFIFO0);
    set(CMDL1, (channel & 0x1F) | CMDL_MODE_HIGH);
    set(CMDH1, (7 << CMDH_STS_SHIFT) | (7 << CMDH_AVGS_SHIFT));
    set(TCTRL0, 1 << TCTRL_TCMD_SHIFT);
    set(SWTRIG, 1);
    next_result()
}

/// The die temperature in milli-degrees Celsius.
pub fn temperature_milli_c() -> Option<i32> {
    set(CTRL, reg(CTRL) | CTRL_RSTFIFO0);
    // Differential, 16-bit, 128 averages, the longest sample time,
    // four conversions in a row of which the last two are Vbe1 and
    // Vbe8: with two, the first came out unsettled (Vbe1 13477
    // against a Vbe8 of 20774, 307 C, MEASURED), as it did on the
    // LPC55S69, whose NXP example discards two.
    // High resolution, the results shifted by three as NXP's example
    // does (its `convResultShift`); the formula is a ratio and does not
    // mind, but the numbers match the example's.
    set(CMDL1, CH_TEMP | (2 << CMDL_CTYPE_SHIFT) | CMDL_MODE_HIGH);
    set(CMDH1, (7 << CMDH_STS_SHIFT) | (7 << CMDH_AVGS_SHIFT) | (3 << CMDH_LOOP_SHIFT));
    set(TCTRL0, 1 << TCTRL_TCMD_SHIFT);
    set(SWTRIG, 1);
    let _ = next_result()?;
    let _ = next_result()?;
    let vbe1 = (next_result()? >> 3) as i64;
    let vbe8 = (next_result()? >> 3) as i64;
    // In thousandths, alpha as 963/100.
    let d = vbe8 - vbe1;
    let num = 783_000 * 963 * d;
    let den = 100 * vbe8 + 963 * d;
    if den == 0 {
        return None;
    }
    Some((num / den - 297_000) as i32)
}
