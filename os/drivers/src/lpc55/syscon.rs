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
const HSLSPICLKSEL: usize = SYSCON + 0x2D0;
const CTIMERCLKSEL0: usize = SYSCON + 0x26C;
const WDTCLKDIV: usize = SYSCON + 0x38C;
const ADCCLKSEL: usize = SYSCON + 0x2A4;
const SDIOCLKSEL: usize = SYSCON + 0x2F8;
const SDIOCLKCTRL: usize = SYSCON + 0x460;
const SDIOCLKDIV: usize = SYSCON + 0x3BC;
const ADCCLKDIV: usize = SYSCON + 0x394;
const MAINCLKSELA: usize = SYSCON + 0x280;
const MAINCLKSELB: usize = SYSCON + 0x284;
const PLL0CLKSEL: usize = SYSCON + 0x290;
const AHBCLKDIV: usize = SYSCON + 0x380;
const FMCCR: usize = SYSCON + 0x400;
const PLL0CTRL: usize = SYSCON + 0x580;
const PLL0STAT: usize = SYSCON + 0x584;
const PLL0NDEC: usize = SYSCON + 0x588;
const PLL0PDEC: usize = SYSCON + 0x58C;
const PLL0SSCG0: usize = SYSCON + 0x590;
const PLL0SSCG1: usize = SYSCON + 0x594;
const CLOCK_CTRL: usize = SYSCON + 0xA18;
const DIEID: usize = SYSCON + 0xFFC;

/// ANACTRL: the analog side of the clock tree (UM11126 chapter 11).
const ANACTRL: usize = 0x4001_3000;
const FRO192M_CTRL: usize = ANACTRL + 0x10;
const XO32M_CTRL: usize = ANACTRL + 0x20;
const XO32M_STATUS: usize = ANACTRL + 0x24;

/// PMC: the power-down controls (UM11126 chapter 13).
const PMC: usize = 0x4002_0000;
const PDRUNCFG0: usize = PMC + 0xB8;
const PDRUNCFGSET0: usize = PMC + 0xC0;
const PDRUNCFGCLR0: usize = PMC + 0xC8;

const FMCCR_FLASHTIM_SHIFT: u32 = 12;
const FMCCR_FLASHTIM_MASK: u32 = 0xF << FMCCR_FLASHTIM_SHIFT;
const FMCCR_PREFEN: u32 = 1 << 5;
const FRO192M_ENA_96MHZCLK: u32 = 1 << 30;
const XO32M_ENABLE_SYSTEM_CLK_OUT: u32 = 1 << 24;
const XO32M_XO_READY: u32 = 1;
const CLOCK_CTRL_XTAL32MHZ_FREQM_ENA: u32 = 1 << 1;
const CLOCK_CTRL_FRO12MHZ_FREQM_ENA: u32 = 1 << 3;
const CLOCK_CTRL_FRO_HF_FREQM_ENA: u32 = 1 << 4;
const CLOCK_CTRL_CLKIN_ENA: u32 = 1 << 5;
const CLOCK_CTRL_FRO1MHZ_CLK_ENA: u32 = 1 << 6;
const PDEN_XTAL32M: u32 = 1 << 8;
const PDEN_PLL0: u32 = 1 << 9;
const PDEN_LDOXO32M: u32 = 1 << 20;
const PDEN_PLL0_SSCG: u32 = 1 << 23;
const PLL0CTRL_CLKEN: u32 = 1 << 21;
const PLL0STAT_LOCK: u32 = 1;
const PLL0NDEC_NREQ: u32 = 1 << 8;
const PLL0PDEC_PREQ: u32 = 1 << 5;
const PLL0SSCG1_MD_REQ: u32 = 1 << 1;
const PLL0SSCG1_MDIV_EXT_SHIFT: u32 = 10;
const PLL0SSCG1_MREQ: u32 = 1 << 26;
const PLL0SSCG1_SEL_EXT: u32 = 1 << 28;

/// A peripheral's clock gate and reset, both in the same set at the
/// same bit: the header gives them identical positions.
#[derive(Clone, Copy)]
pub struct Periph {
    set: usize,
    bit: u32,
}

impl Periph {
    pub const fn new(set: usize, bit: u32) -> Periph {
        Periph { set, bit }
    }
}

pub const IOCON: Periph = Periph { set: 0, bit: 1 << 13 };
pub const GPIO0: Periph = Periph { set: 0, bit: 1 << 14 };
pub const GPIO1: Periph = Periph { set: 0, bit: 1 << 15 };
pub const FLEXCOMM0: Periph = Periph { set: 1, bit: 1 << 11 };

/// Flexcomm `index`'s gate and reset: `AHBCLKCTRL1` bits 11 to 18
/// for Flexcomm 0 to 7 (UM11126 4.5.18).
pub const fn flexcomm(index: usize) -> Periph {
    Periph { set: 1, bit: 1 << (11 + index) }
}

/// Flexcomm `index`'s register block (UM11126 Table 596): the first
/// five sit together, the last three a little further on.
pub const fn flexcomm_base(index: usize) -> usize {
    if index < 5 {
        0x4008_6000 + index * 0x1000
    } else {
        0x4009_6000 + (index - 5) * 0x1000
    }
}

/// The inverse: which Flexcomm a block address belongs to (a board
/// tree names the console by address).
pub const fn flexcomm_index(base: usize) -> usize {
    if base < 0x4009_6000 {
        (base - 0x4008_6000) / 0x1000
    } else {
        5 + (base - 0x4009_6000) / 0x1000
    }
}
pub const TIMER0: Periph = Periph { set: 1, bit: 1 << 26 };
pub const WWDT: Periph = Periph { set: 0, bit: 1 << 22 };
pub const RTC: Periph = Periph { set: 0, bit: 1 << 23 };
pub const INPUTMUX: Periph = Periph { set: 0, bit: 1 << 11 };
pub const PINT: Periph = Periph { set: 0, bit: 1 << 18 };
pub const CRC: Periph = Periph { set: 0, bit: 1 << 21 };
pub const DMA0: Periph = Periph { set: 0, bit: 1 << 20 };
pub const MAILBOX: Periph = Periph { set: 0, bit: 1 << 26 };
pub const ADC: Periph = Periph { set: 0, bit: 1 << 27 };
pub const RNG: Periph = Periph { set: 2, bit: 1 << 13 };
pub const HASH: Periph = Periph { set: 2, bit: 1 << 18 };
pub const HS_LSPI: Periph = Periph { set: 2, bit: 1 << 28 };
pub const SDIO: Periph = Periph { set: 2, bit: 1 << 3 };
pub const FREQME: Periph = Periph { set: 2, bit: 1 << 8 };
pub const ANALOG_CTRL: Periph = Periph { set: 2, bit: 1 << 27 };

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

/// The high-speed SPI's clock, same choices as a Flexcomm's
/// (`HSLSPICLKSEL`, UM11126 Table 87), no fractional generator.
pub fn hs_spi_clock(clk: FlexcommClock) {
    set(HSLSPICLKSEL, clk as u32);
}

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// What feeds a CTIMER (`CTIMERCLKSELn.SEL`, UM11126 Tables 67 to 71):
/// 0 main clock, 1 PLL0, 3 FRO 96 MHz, 4 FRO 1 MHz, 6 the 32 kHz
/// oscillator; reset 7 is no clock at all.
#[derive(Clone, Copy)]
pub enum CtimerClock {
    Main = 0,
    Pll0 = 1,
    Fro96M = 3,
    Fro1M = 4,
    Osc32K = 6,
}

pub fn ctimer_clock(index: usize, clk: CtimerClock) {
    set(CTIMERCLKSEL0 + index * 4, clk as u32);
}

/// Run the watchdog clock: the 1 MHz FRO enabled toward the world
/// (`CLOCK_CTRL.FRO1MHZ_CLK_ENA`) and `WDTCLKDIV` un-halted at divide
/// by one. The divider resets halted (UM11126 Table 105), so a
/// watchdog armed without this never counts.
pub fn wdt_clock_run() {
    set(CLOCK_CTRL, reg(CLOCK_CTRL) | CLOCK_CTRL_FRO1MHZ_CLK_ENA);
    set(WDTCLKDIV, 0);
}

/// Clock the ADC from FRO 96 MHz through a divider of `div` (1 to
/// 256): `ADCCLKSEL` 2 is the FRO, and `ADCCLKDIV` resets halted (UM
/// 4.5.39, 4.5.53), so the divider is written un-halted.
pub fn adc_clock(div: u32) {
    set(ADCCLKSEL, 2);
    set(ADCCLKDIV, (div.clamp(1, 256) - 1) & 0xFF);
}

/// Clock the SD host from FRO 96 MHz through a divider of `div` (1 to
/// 256): `SDIOCLKSEL` 3 is the FRO (UM11126 Table 90), and
/// `SDIOCLKDIV` resets halted, so it is written un-halted.
pub fn sdio_clock(div: u32) {
    set(SDIOCLKSEL, 3);
    set(SDIOCLKDIV, (div.clamp(1, 256) - 1) & 0xFF);
}

/// Delay the SD host's sample and drive clocks by `sample` and `drive`
/// steps of 250 ps (`SDIOCLKCTRL`, UM11126 Table 120), with their
/// enable bits; the phase shifter stays bypassed.
pub fn sdio_clock_delays(sample: u32, drive: u32) {
    set(
        SDIOCLKCTRL,
        (1 << 31) | ((sample & 0x1F) << 24) | (1 << 23) | ((drive & 0x1F) << 16),
    );
}

/// The silicon revision from `DIEID.REV_ID`: 0 is revision 0A, 1 is
/// revision 1B. The two differ in their ceiling (100 against 150 MHz,
/// UM11126 4.4.1), so the clock plan reads this before choosing.
pub fn chip_revision() -> u32 {
    reg(DIEID) & 0xF
}

/// Program the flash access time for a core clock of `hz`
/// (`FMCCR.FLASHTIM`, UM11126 Table 113): the number of clocks minus
/// one, from 0 at 11 MHz to 0xB at 150 MHz. Set before speeding up and
/// after slowing down, which is the order the manual gives (14.4).
pub fn flash_wait_states(hz: u32) {
    const STEPS: [u32; 12] = [
        11_000_000, 22_000_000, 33_000_000, 44_000_000, 55_000_000, 66_000_000,
        77_000_000, 88_000_000, 100_000_000, 115_000_000, 130_000_000, 150_000_000,
    ];
    let tim = STEPS.iter().position(|&ceiling| hz <= ceiling).unwrap_or(11) as u32;
    let v = reg(FMCCR) & !FMCCR_FLASHTIM_MASK;
    set(FMCCR, v | (tim << FMCCR_FLASHTIM_SHIFT) | FMCCR_PREFEN);
}

/// Run the core on FRO_HF at its full 96 MHz: the clock the ROM already
/// hands over on, minus the AHB divider of two it leaves in place. No
/// voltage change is needed: the default core voltage covers every
/// frequency up to 100 MHz (UM11126 Table 316).
pub fn run_on_fro_hf_96() {
    enable(ANALOG_CTRL);
    set(FRO192M_CTRL, reg(FRO192M_CTRL) | FRO192M_ENA_96MHZCLK);
    flash_wait_states(96_000_000);
    set(MAINCLKSELA, 3);
    set(MAINCLKSELB, 0);
    set(AHBCLKDIV, 0);
}

/// Power the 16 to 32 MHz crystal and route it as `clk_in`, the PLL's
/// and the frequency meter's reference (UM11126 11.5.7, 11.5.8, 4.5.75).
/// False if the oscillator never reports ready, which on a board without
/// the crystal is the honest answer.
pub fn crystal_start() -> bool {
    enable(ANALOG_CTRL);
    set(PDRUNCFGCLR0, PDEN_XTAL32M | PDEN_LDOXO32M);
    set(XO32M_CTRL, reg(XO32M_CTRL) | XO32M_ENABLE_SYSTEM_CLK_OUT);
    set(CLOCK_CTRL, reg(CLOCK_CTRL) | CLOCK_CTRL_CLKIN_ENA | CLOCK_CTRL_XTAL32MHZ_FREQM_ENA);
    for _ in 0..1_000_000u32 {
        if reg(XO32M_STATUS) & XO32M_XO_READY != 0 {
            return true;
        }
    }
    false
}

/// Bring PLL0 up from `clk_in` and run the core on it: Fout = clk_in
/// times `m` over (`n` times 2 `p`) (UM11126 4.6.6.3.1). The bandwidth
/// settings SELP and SELI follow the manual's formulas for `m`
/// (4.6.6.3.2); `m` goes through `PLL0SSCG1.MDIV_EXT` because PLL0 has
/// no MDEC register (Table 126). The write order is NXP's own: power
/// the PLL down, program it, latch each divider with its request bit,
/// power up, wait for lock. Lock is trustworthy here because the
/// reference after the pre-divider is under 20 MHz (4.6.6.2.1).
///
/// Returns the frequency now running, or `None` if the PLL never
/// locked, in which case the core is still on whatever it was.
pub fn run_on_pll0(clkin_hz: u32, n: u32, m: u32, p: u32) -> Option<u32> {
    let fout = ((clkin_hz as u64 * m as u64) / (n as u64 * 2 * p as u64)) as u32;
    let selp = (m / 4 + 1).min(31);
    let seli = if m >= 8000 {
        1
    } else if m >= 122 {
        8000 / m
    } else {
        2 * (m / 4) + 3
    }
    .min(63);

    set(PLL0CLKSEL, 1); // clk_in
    set(PDRUNCFGSET0, PDEN_PLL0 | PDEN_PLL0_SSCG);
    set(PLL0CTRL, PLL0CTRL_CLKEN | (seli << 4) | (selp << 10));
    set(PLL0NDEC, n);
    set(PLL0NDEC, n | PLL0NDEC_NREQ);
    set(PLL0PDEC, p);
    set(PLL0PDEC, p | PLL0PDEC_PREQ);
    set(PLL0SSCG0, 0);
    let sscg1 = (m << PLL0SSCG1_MDIV_EXT_SHIFT) | PLL0SSCG1_SEL_EXT;
    set(PLL0SSCG1, sscg1);
    set(PLL0SSCG1, sscg1 | PLL0SSCG1_MD_REQ | PLL0SSCG1_MREQ);
    set(PDRUNCFGCLR0, PDEN_PLL0 | PDEN_PLL0_SSCG);
    let mut locked = false;
    for _ in 0..2_000_000u32 {
        if reg(PLL0STAT) & PLL0STAT_LOCK != 0 {
            locked = true;
            break;
        }
    }
    if !locked {
        set(PDRUNCFGSET0, PDEN_PLL0 | PDEN_PLL0_SSCG);
        return None;
    }
    // Going up: wait states first, then the divider, then the switch
    // (UM11126 14.4, 4.6.6.5.2).
    flash_wait_states(fout);
    set(AHBCLKDIV, 0);
    set(MAINCLKSELB, 1);
    Some(fout)
}

/// Let the frequency meter see a source: `CLOCK_CTRL` gates the
/// crystal and the FROs toward it individually, and the 1 MHz FRO
/// toward everything (UM11126 4.5.75). `source` is the meter's own
/// numbering (Table 380); sources without a gate need nothing.
pub fn meter_enable(source: u32) {
    let bit = match source {
        0 => CLOCK_CTRL_XTAL32MHZ_FREQM_ENA,
        1 => CLOCK_CTRL_FRO12MHZ_FREQM_ENA,
        2 => CLOCK_CTRL_FRO_HF_FREQM_ENA,
        3 => CLOCK_CTRL_FRO1MHZ_CLK_ENA,
        _ => return,
    };
    set(CLOCK_CTRL, reg(CLOCK_CTRL) | bit);
}

/// Flash prefetch on or off (`FMCCR.PREFEN`): off while the
/// controller programs or erases (UM11126 4.5.61).
pub fn flash_prefetch(on: bool) {
    let v = reg(FMCCR) & !FMCCR_PREFEN;
    set(FMCCR, if on { v | FMCCR_PREFEN } else { v });
}

/// Step the core down to FRO_HF (96 MHz) for a flash operation: wait
/// states for 96 MHz first, then the selector, which is synchronous
/// and safe with both clocks running (UM11126 4.5.35). The PLL keeps
/// running for the way back.
pub fn main_select_a_fro_hf() {
    set(MAINCLKSELB, 0);
    flash_wait_states(96_000_000);
}

/// Back onto PLL0 after [`main_select_a_fro_hf`]: wait states for the
/// PLL's rate first, then the selector. Only valid while the PLL is
/// locked and was the main clock before.
pub fn main_select_pll0() {
    flash_wait_states(150_000_000);
    set(MAINCLKSELB, 1);
}

/// Everything `main_clock_hz` and `/dev/clk` read, in one place.
#[derive(Clone, Copy)]
pub struct ClockTree {
    pub sel_a: u32,
    pub sel_b: u32,
    pub ahb_div: u32,
    pub flashtim: u32,
    pub pll0_sel: u32,
    pub pll0_n: u32,
    pub pll0_m: u32,
    pub pll0_p: u32,
    pub pll0_locked: bool,
    pub pll0_powered: bool,
    pub crystal_ready: bool,
    pub clkin_hz: u32,
}

impl ClockTree {
    pub fn read(clkin_hz: u32) -> ClockTree {
        ClockTree {
            sel_a: reg(MAINCLKSELA) & 0x3,
            sel_b: reg(MAINCLKSELB) & 0x7,
            ahb_div: reg(AHBCLKDIV) & 0xff,
            flashtim: (reg(FMCCR) & FMCCR_FLASHTIM_MASK) >> FMCCR_FLASHTIM_SHIFT,
            pll0_sel: reg(PLL0CLKSEL) & 0x7,
            pll0_n: reg(PLL0NDEC) & 0xff,
            pll0_m: (reg(PLL0SSCG1) >> PLL0SSCG1_MDIV_EXT_SHIFT) & 0xffff,
            pll0_p: reg(PLL0PDEC) & 0x1f,
            pll0_locked: reg(PLL0STAT) & PLL0STAT_LOCK != 0,
            pll0_powered: reg(PDRUNCFG0) & PDEN_PLL0 == 0,
            crystal_ready: reg(XO32M_STATUS) & XO32M_XO_READY != 0,
            clkin_hz,
        }
    }

    /// The main clock before the AHB divider, from the selectors:
    /// `None` for a source this does not model (PLL1, the 32 kHz
    /// oscillator, a PLL0 with its bypasses set).
    pub fn main_hz(&self) -> Option<u32> {
        // MAINCLKSELA: 0 FRO 12 MHz, 1 clk_in, 2 FRO 1 MHz, 3 FRO_HF.
        let a = match self.sel_a {
            0 => Some(12_000_000),
            1 => Some(self.clkin_hz),
            2 => Some(1_000_000),
            _ => Some(96_000_000),
        };
        match self.sel_b {
            0 => a,
            1 => {
                let src = match self.pll0_sel {
                    0 => 12_000_000u64,
                    1 => self.clkin_hz as u64,
                    2 => 1_000_000,
                    _ => return None,
                };
                if self.pll0_n == 0 || self.pll0_p == 0 || !self.pll0_powered {
                    return None;
                }
                Some((src * self.pll0_m as u64 / (self.pll0_n as u64 * 2 * self.pll0_p as u64)) as u32)
            }
            _ => None,
        }
    }

    /// What the core runs on: the main clock through the AHB divider.
    pub fn cpu_hz(&self) -> Option<u32> {
        self.main_hz().map(|hz| hz / (self.ahb_div + 1))
    }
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
pub fn main_clock_hz(clkin_hz: u32) -> (Option<u32>, (u32, u32, u32)) {
    let t = ClockTree::read(clkin_hz);
    (t.cpu_hz(), (t.sel_a, t.sel_b, t.ahb_div))
}
