//! The frequency meter: two 31-bit counters, one on a reference clock
//! and one on a target, and a capture of the target's count when the
//! reference has counted 2^scale edges (UM11126 11.6.1, 11.5.3). With
//! the crystal as the reference this measures any on-chip clock to
//! crystal accuracy, without a scope and without trusting a selector.
//!
//! Three enables gate it, all silent when missing: the meter's own AHB
//! clock and reset (`AHBCLKCTRL2.FREQME`), the input multiplexer's
//! clock while its select registers are written (`AHBCLKCTRL0.MUX`),
//! and per-source enables in `SYSCON.CLOCK_CTRL` for the crystal and
//! the FROs (4.5.75). Register truth: NXP's `LPC55S69_cm33_core0.h`.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const INPUTMUX: usize = 0x4000_6000;
const FREQMEAS_REF: usize = INPUTMUX + 0x180;
const FREQMEAS_TARGET: usize = INPUTMUX + 0x184;
const FREQ_ME_CTRL: usize = 0x4001_3000 + 0xC;
const PROG: u32 = 1 << 31;

/// What the meter can look at (UM11126 Table 380).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Crystal = 0,
    Fro12M = 1,
    Fro96M = 2,
    Fro1M = 3,
    Osc32K = 4,
    Main = 5,
}

/// Count `target` while `reference` (of `reference_hz`) counts
/// 2^`scale` edges, and return the target's frequency. `None` if the
/// meter never finishes, which is a reference that is not running.
///
/// The reference count is what bounds accuracy: `scale` 16 is one part
/// in 65536 and takes 4 ms from a 16 MHz crystal. The target counter is
/// 31 bits, so the target may be up to 2^(31 - scale) times faster than
/// the reference.
pub fn measure(target: Source, reference: Source, reference_hz: u32, scale: u32) -> Option<u32> {
    syscon::enable(syscon::FREQME);
    syscon::enable(syscon::INPUTMUX);
    syscon::meter_enable(target as u32);
    syscon::meter_enable(reference as u32);
    unsafe {
        write_volatile(FREQMEAS_REF as *mut u32, reference as u32);
        write_volatile(FREQMEAS_TARGET as *mut u32, target as u32);
        write_volatile(FREQ_ME_CTRL as *mut u32, PROG | (scale & 0x1f));
    }
    let mut cap = None;
    for _ in 0..4_000_000u32 {
        let v = unsafe { read_volatile(FREQ_ME_CTRL as *const u32) };
        if v & PROG == 0 {
            cap = Some(v & 0x7fff_ffff);
            break;
        }
    }
    // A target that is not running counts nothing, and the meter
    // still finishes because the reference did; report that as no
    // measurement rather than as 0 Hz.
    let cap = cap? as u64;
    if cap == 0 {
        return None;
    }
    let edges = (1u64 << scale) - 1;
    Some((cap * reference_hz as u64 / edges) as u32)
}
