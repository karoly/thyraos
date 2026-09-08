//! The frequency meter: one clock counted against another.
//!
//! `FREQME0` at 0x4001_1000 (header) counts the target clock for
//! 2^scale cycles of the reference and leaves the count in `CTRL_R`;
//! the frequency is `(count - 2) * f_ref / 2^scale` (NXP's
//! `FREQME_CalculateTargetClkFreq`, which subtracts the two). Which
//! clocks it sees is `INPUTMUX`'s business: `FREQMEAS_REF` at +0x180
//! and `FREQMEAS_TAR` at +0x184 (header), with the same source
//! numbering on both (NXP's `fsl_inputmux_connections.h`).

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const FREQME: usize = 0x4001_1000;
const CTRL: usize = FREQME + 0x00;
const INPUTMUX: usize = 0x4000_6000;
const FREQMEAS_REF: usize = INPUTMUX + 0x180;
const FREQMEAS_TAR: usize = INPUTMUX + 0x184;

const CTRL_R_RESULT_MASK: u32 = 0x7FFF_FFFF;
const CTRL_MEASURE_IN_PROGRESS: u32 = 1 << 31;

/// A clock the meter can count, numbered as `INPUTMUX` numbers them.
#[derive(Clone, Copy)]
pub enum Source {
    /// The crystal oscillator's output (`clk_in`).
    Crystal = 0,
    Fro12M = 1,
    FroHf = 2,
    Osc32K = 4,
    /// The core's AHB clock: the main clock through `AHBCLKDIV`.
    CpuAhb = 5,
    ClkIn0Pin = 6,
    ClkIn1Pin = 7,
}

/// Count `target` against `reference` for 2^`scale` reference cycles
/// and return the target's frequency, `reference` running at
/// `ref_hz`. `None` if the measurement never completes, which is what
/// a stopped clock on either side looks like.
pub fn measure(target: Source, reference: Source, ref_hz: u32, scale: u32) -> Option<u32> {
    syscon::enable(syscon::INPUTMUX);
    syscon::enable(syscon::FREQME);
    syscon::meter_enable();
    unsafe {
        write_volatile(FREQMEAS_REF as *mut u32, reference as u32);
        write_volatile(FREQMEAS_TAR as *mut u32, target as u32);
        write_volatile(CTRL as *mut u32, (scale & 0x1F) | CTRL_MEASURE_IN_PROGRESS);
    }
    for _ in 0..4_000_000u32 {
        let r = unsafe { read_volatile(CTRL as *const u32) };
        if r & CTRL_MEASURE_IN_PROGRESS == 0 {
            let count = (r & CTRL_R_RESULT_MASK) as u64;
            return Some(((count.saturating_sub(2) * ref_hz as u64) >> scale) as u32);
        }
    }
    None
}
