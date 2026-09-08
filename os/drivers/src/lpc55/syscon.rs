//! SYSCON: clock gates, peripheral resets and the Flexcomm clock mux.
//!
//! The gate and reset registers come in set/clear pairs, so enabling a
//! peripheral is two single-bit writes and never a read-modify-write.
//! Bit numbers below are from `SYSCON_AHBCLKCTRL*_*_MASK` and
//! `SYSCON_PRESETCTRL*_*_MASK` in NXP's header.

use core::ptr::{read_volatile, write_volatile};

const SYSCON: usize = 0x4000_0000;
/// AHBCLKCTRLSET[n] and PRESETCTRLCLR[n]: 4 bytes apart per set.
const AHBCLKCTRLSET: usize = SYSCON + 0x220;
const PRESETCTRLCLR: usize = SYSCON + 0x140;
const FCCLKSEL0: usize = SYSCON + 0x2B0;
const MAINCLKSELA: usize = SYSCON + 0x280;
const MAINCLKSELB: usize = SYSCON + 0x284;
const AHBCLKDIV: usize = SYSCON + 0x380;

/// A peripheral's clock gate and reset, both in the same set at the
/// same bit: the header gives them identical positions.
#[derive(Clone, Copy)]
pub struct Periph {
    set: usize,
    bit: u32,
}

pub const IOCON: Periph = Periph { set: 0, bit: 1 << 13 };
pub const GPIO0: Periph = Periph { set: 0, bit: 1 << 14 };
pub const GPIO1: Periph = Periph { set: 0, bit: 1 << 15 };
pub const FLEXCOMM0: Periph = Periph { set: 1, bit: 1 << 11 };

/// Ungate the clock and release the reset.
pub fn enable(p: Periph) {
    unsafe {
        write_volatile((AHBCLKCTRLSET + p.set * 4) as *mut u32, p.bit);
        write_volatile((PRESETCTRLCLR + p.set * 4) as *mut u32, p.bit);
    }
}

/// Which clock feeds a Flexcomm's fractional rate generator.
/// `FCCLKSEL0.SEL`: 0 main clock, 1 PLL0 divided, 2 FRO 12 MHz, 3 FRO
/// 96 MHz.
#[derive(Clone, Copy)]
pub enum FlexcommClock {
    Main = 0,
    Fro12M = 2,
    Fro96M = 3,
}

pub fn flexcomm_clock(index: usize, clk: FlexcommClock) {
    unsafe { write_volatile((FCCLKSEL0 + index * 4) as *mut u32, clk as u32) }
}

/// The main clock the core is running on, decoded from the selectors
/// the boot ROM left behind, with the raw `(MAINCLKSELA, MAINCLKSELB,
/// AHBCLKDIV)` for the boot line to show.
///
/// NXP's board file for the FRO12M configuration reads as if the ROM
/// hands over on the 12 MHz FRO. It does not, on this silicon: the
/// first image measured its tick running four times fast, which is
/// FRO_HF at 96 MHz through an AHB divider of two. So the clock is
/// read, never assumed. `None` for a selector this does not decode.
pub fn main_clock_hz() -> (Option<u32>, (u32, u32, u32)) {
    let (a, b, div) = unsafe {
        (
            read_volatile(MAINCLKSELA as *const u32) & 0x3,
            read_volatile(MAINCLKSELB as *const u32) & 0x7,
            read_volatile(AHBCLKDIV as *const u32) & 0xff,
        )
    };
    // MAINCLKSELA: 0 FRO 12 MHz, 1 CLKIN, 2 FRO 1 MHz, 3 FRO 96 MHz.
    // MAINCLKSELB: 0 passes A through; 1 and 2 are the PLLs, 3 the
    // 32 kHz oscillator, none of which this decodes.
    let src = match (b, a) {
        (0, 0) => Some(12_000_000),
        (0, 2) => Some(1_000_000),
        (0, 3) => Some(96_000_000),
        _ => None,
    };
    (src.map(|hz| hz / (div + 1)), (a, b, div))
}
