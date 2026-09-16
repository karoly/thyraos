//! SYSCON, SCG and the flash controller's wait states: what it takes
//! to gate a peripheral, pick a Flexcomm's clock and run the core on
//! something faster than the boot ROM's 12 MHz FRO.
//!
//! The gate and reset registers come in set/clear pairs, so enabling a
//! peripheral is two single-bit writes and never a read-modify-write.
//! Bit numbers are from `SYSCON_AHBCLKCTRL*_*_MASK` and
//! `SYSCON_PRESETCTRL*_*_MASK` in NXP's header; the clock and reset
//! bits of a peripheral sit at the same position in the same set.
//!
//! The main clock is not a SYSCON selector on this part: the SCG's
//! `RCCR.SCS` chooses it (2 the 12 MHz FRO, 3 FRO_HF, 5 PLL0) and
//! `CSR.SCS` reports what is actually in use, which is what NXP's
//! `CLOCK_AttachClk` waits for after a switch. FRO_HF is the SCG's
//! FIRC, 48 or 144 MHz by `FIRCCFG.RANGE`; the ROM leaves it running
//! at 48 MHz on this board (read on silicon) but the core on FRO12M.

use core::ptr::{read_volatile, write_volatile};

const SYSCON: usize = 0x4000_0000;
/// AHBCLKCTRLSET[n] and PRESETCTRLCLR[n]: 4 bytes apart per set.
const AHBCLKCTRL0: usize = SYSCON + 0x200;
const AHBCLKCTRLSET: usize = SYSCON + 0x220;
const PRESETCTRL0: usize = SYSCON + 0x100;
const PRESETCTRLSET: usize = SYSCON + 0x120;
const PRESETCTRLCLR: usize = SYSCON + 0x140;
/// FCCLKSEL[10] and FLEXCOMMCLKDIV[10], one word per LP_FLEXCOMM.
const FCCLKSEL: usize = SYSCON + 0x2B0;
const FLEXCOMMCLKDIV: usize = SYSCON + 0x850;
const AHBCLKDIV: usize = SYSCON + 0x380;
/// `CTIMERCLKSEL[5]` at 0x26C and `CTIMERCLKDIV[5]` at 0x3D0, one word
/// per CTIMER; `WDT0CLKDIV` at 0x38C (header).
const CTIMERCLKSEL: usize = SYSCON + 0x26C;
const CTIMERCLKDIV: usize = SYSCON + 0x3D0;
const WDT0CLKDIV: usize = SYSCON + 0x38C;
/// `ADC0CLKSEL` at 0x2A4 (2 is FRO_HF, NXP's `kFRO_HF_to_ADC0`) and
/// `ADC0CLKDIV` at 0x394 (header).
const ADC0CLKSEL: usize = SYSCON + 0x2A4;
const ADC0CLKDIV: usize = SYSCON + 0x394;
const ADC0CLK_FRO_HF: u32 = 2;
/// `FLEXSPICLKSEL` at 0x4A8 (3 is FRO_HF, NXP's `kFRO_HF_to_FLEXSPI`)
/// and `FLEXSPICLKDIV` at 0x4AC (header).
const FLEXSPICLKSEL: usize = SYSCON + 0x4A8;
const FLEXSPICLKDIV: usize = SYSCON + 0x4AC;
const FLEXSPICLK_FRO_HF: u32 = 3;
/// `I3C0FCLKSEL` at 0x530 with `I3C0FCLKDIV` at 0x540, `I3C1FCLKSEL` at
/// 0xB30 with `I3C1FCLKDIV` at 0xB40 (header). Selector 3 is FRO_HF.
const I3C_FCLKSEL: [usize; 2] = [SYSCON + 0x530, SYSCON + 0xB30];
const I3C_FCLKDIV: [usize; 2] = [SYSCON + 0x540, SYSCON + 0xB40];
const I3C_FCLK_FRO_HF: u32 = 3;
/// `CLOCK_CTRL`: which source clocks are routed to the frequency
/// meter (and USB host, LPTMR): bit 1 `CLKIN_ENA_FM_USBH_LPT`, bit 3
/// `FRO12MHZ_ENA`, bit 4 `FRO_HF_ENA`, bit 5 `CLKIN_ENA` (header).
/// NXP's meter example sets the first three.
const CLOCK_CTRL: usize = SYSCON + 0xA18;
const CLOCK_CTRL_CLKIN_ENA_FM: u32 = 1 << 1;
const CLOCK_CTRL_FRO12MHZ_ENA: u32 = 1 << 3;
const CLOCK_CTRL_FRO_HF_ENA: u32 = 1 << 4;
/// `CLOCK_CTRL.FRO1MHZ_CLK_ENA`: the 1 MHz clock to its users (the
/// watchdog, the CTIMERs' selector 0), and `FRO1MHZ_ENA` for the meter.
const CLOCK_CTRL_FRO1MHZ_ENA: u32 = 1 << 2;
const CLOCK_CTRL_FRO1MHZ_CLK_ENA: u32 = 1 << 6;
/// The SRAM controllers' automatic clock gating: RAMB to RAMH in
/// `AUTOCLKGATEOVERRIDE`, RAMX and RAMA in `AUTOCLKGATEOVERRIDEC`
/// (bits 30 and 31). A set bit disables the gating.
const AUTOCLKGATEOVERRIDEC: usize = SYSCON + 0xE2C;
const AUTOCLKGATEOVERRIDEC_RAMX: u32 = 1 << 30;
const AUTOCLKGATEOVERRIDEC_RAMA: u32 = 1 << 31;
/// `ECC_ENABLE_CTRL`: bit 0 RAMA, bit 1 RAMB and RAMX, bit 2 RAMC and
/// RAMD, bit 3 RAME and RAMF.
const ECC_ENABLE_CTRL: usize = SYSCON + 0xE44;

const SCG: usize = 0x4004_4000;
const SCG_TRIM_LOCK: usize = SCG + 0x08;
const SCG_CSR: usize = SCG + 0x10;
const SCG_RCCR: usize = SCG + 0x14;
const SCG_SOSCCSR: usize = SCG + 0x100;
const SCG_SOSCCFG: usize = SCG + 0x108;
const SCG_FIRCCSR: usize = SCG + 0x300;
const SCG_FIRCCFG: usize = SCG + 0x308;
/// PLL0 is the SCG's "APLL"; the header names its registers so.
const SCG_APLLCSR: usize = SCG + 0x500;
const SCG_APLLCTRL: usize = SCG + 0x504;
const SCG_APLLNDIV: usize = SCG + 0x50C;
const SCG_APLLMDIV: usize = SCG + 0x510;
const SCG_APLLPDIV: usize = SCG + 0x514;
const SCG_APLLLOCK_CNFG: usize = SCG + 0x518;
const SCG_APLLSSCG0: usize = SCG + 0x524;
const SCG_APLLSSCG1: usize = SCG + 0x528;
const SCG_LDOCSR: usize = SCG + 0x800;

/// SPC, the system power controller: the regulators' active-mode
/// voltage levels and the SRAM's operating voltage (header).
const SPC: usize = 0x4004_5000;
const SPC_SC: usize = SPC + 0x10;
const SPC_SRAMCTL: usize = SPC + 0x40;
const SPC_ACTIVE_CFG: usize = SPC + 0x100;
const SPC_SC_BUSY: u32 = 1;
const SPC_SRAMCTL_VSM_MASK: u32 = 0x3;
const SPC_SRAMCTL_REQ: u32 = 1 << 30;
const SPC_SRAMCTL_ACK: u32 = 1 << 31;
const ACTIVE_CFG_CORELDO_VDD_LVL_SHIFT: u32 = 2;
const ACTIVE_CFG_CORELDO_VDD_LVL_MASK: u32 = 0x3 << ACTIVE_CFG_CORELDO_VDD_LVL_SHIFT;
const ACTIVE_CFG_DCDC_VDD_LVL_SHIFT: u32 = 10;
const ACTIVE_CFG_DCDC_VDD_LVL_MASK: u32 = 0x3 << ACTIVE_CFG_DCDC_VDD_LVL_SHIFT;
/// The regulators' level codes on this part (NXP's `fsl_spc.h`, the
/// branch without `*_VOLTAGE_LEVEL_DECREASE`, which the MCXN947's
/// feature header does not define): 1 is mid drive (1.0 V, the reset
/// value, read on silicon as `ACTIVE_CFG` 0x3F101615), 2 is the
/// normal, "over-drive" level (1.2 V) the 150 MHz configuration asks
/// for, for both the core LDO and the DC-DC.
const VDD_LVL_OVER: u32 = 2;
/// `SRAMCTL.VSM`: 1 is 1.0 V, 2 is 1.1 V (NXP's current `fsl_spc.h`);
/// 3 is the 1.2 V NXP's older `kSPC_sramOperateAt1P2V` named, which
/// this board's `clock_config.c` requests for 150 MHz. Bet, settled
/// by the ACK bit: the wait below is bounded and reported.
const SRAM_VSM_1V2: u32 = 3;

const SOSCCSR_SOSCEN: u32 = 1 << 0;
const SOSCCSR_SOSCCM: u32 = 1 << 16;
const SOSCCSR_LK: u32 = 1 << 23;
const SOSCCSR_SOSCVLD: u32 = 1 << 24;
const SOSCCSR_SOSCERR: u32 = 1 << 26;
const SOSCCFG_EREFS: u32 = 1 << 2;
const SOSCCFG_RANGE_SHIFT: u32 = 4;
const LDOCSR_LDOEN: u32 = 1 << 0;
const APLLCSR_PWREN: u32 = 1 << 0;
const APLLCSR_CLKEN: u32 = 1 << 1;
const APLLCSR_CM: u32 = 1 << 16;
const APLLCSR_CMRE: u32 = 1 << 17;
const APLLCSR_LOCK: u32 = 1 << 24;
const APLLCTRL_SELI_SHIFT: u32 = 4;
const APLLCTRL_SELP_SHIFT: u32 = 10;
const APLLCTRL_BYPASSPOSTDIV2: u32 = 1 << 16;
const APLLCTRL_BYPASSPREDIV: u32 = 1 << 19;
const APLLCTRL_BYPASSPOSTDIV: u32 = 1 << 20;
const APLLCTRL_SOURCE_SHIFT: u32 = 25;
/// `APLLCTRL.SOURCE`: 0 the crystal (SOSC), 1 FRO_HF, 2 the 32 kHz
/// oscillator (NXP's `CLOCK_GetPLL0InClockRate`).
const APLL_SOURCE_FRO_HF: u32 = 1;
const APLL_REQ: u32 = 1 << 31;
const TRIM_LOCK_UNLOCK_KEY: u32 = 0x5A5A_0001;

/// FMU0, the flash controller; `FCTRL.RWSC` is the read wait-state
/// count, bits 3:0.
const FMU_FCTRL: usize = 0x4004_3008;
const FCTRL_RWSC_MASK: u32 = 0xF;

/// `SCS` in both `RCCR` (the request) and `CSR` (the fact): bits 27:24.
const SCS_SHIFT: u32 = 24;
const SCS_MASK: u32 = 0xF << SCS_SHIFT;
pub const SCS_FRO12M: u32 = 2;
pub const SCS_FRO_HF: u32 = 3;
pub const SCS_PLL0: u32 = 5;

const FIRCCSR_FIRCEN: u32 = 1 << 0;
const FIRCCSR_SCLK_PERIPH_EN: u32 = 1 << 4;
const FIRCCSR_FCLK_PERIPH_EN: u32 = 1 << 5;
const FIRCCSR_LK: u32 = 1 << 23;
const FIRCCSR_FIRCVLD: u32 = 1 << 24;
/// `FIRCCFG.RANGE`: 0 is 48 MHz, 1 is 144 MHz.
const FIRCCFG_RANGE_144M: u32 = 1;

/// A clock divider word's control bits: bit 29 resets the divider,
/// bit 30 halts it, and the low byte holds the divisor minus one.
/// NXP's `CLOCK_SetClkDiv` writes reset then the value, and reads
/// either control bit as "off".
const CLKDIV_RESET: u32 = 1 << 29;
const CLKDIV_HALT: u32 = 1 << 30;

pub const FRO12M_HZ: u32 = 12_000_000;
pub const FRO_HF_48M_HZ: u32 = 48_000_000;
pub const FRO_HF_144M_HZ: u32 = 144_000_000;

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// A peripheral's clock gate and reset, both in the same set at the
/// same bit.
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

pub const PORT0: Periph = Periph { set: 0, bit: 1 << 13 };
pub const PORT1: Periph = Periph { set: 0, bit: 1 << 14 };
pub const GPIO0: Periph = Periph { set: 0, bit: 1 << 19 };
pub const GPIO1: Periph = Periph { set: 0, bit: 1 << 20 };
/// `AHBCLKCTRL0.MUX`, the INPUTMUX.
pub const INPUTMUX: Periph = Periph { set: 0, bit: 1 << 12 };
pub const FREQME: Periph = Periph { set: 2, bit: 1 << 8 };
pub const WWDT0: Periph = Periph { set: 0, bit: 1 << 28 };
pub const CRC: Periph = Periph { set: 0, bit: 1 << 27 };
pub const DMA0: Periph = Periph { set: 0, bit: 1 << 26 };
pub const FLEXSPI: Periph = Periph { set: 0, bit: 1 << 11 };
pub const MAILBOX: Periph = Periph { set: 0, bit: 1 << 31 };
/// The eIQ Neutron NPU: `AHBCLKCTRL3` and `PRESETCTRL3` bit 21, NXP's
/// `kCLOCK_Neutron` and `kNEUTRON_RST_SHIFT_RSTn`.
pub const NEUTRON: Periph = Periph { set: 3, bit: 1 << 21 };
/// The PowerQUAD DSP accelerator: `AHBCLKCTRL2` and `PRESETCTRL2`
/// bit 19, NXP's `kCLOCK_PowerQuad` and `kPOWERQUAD_RST_SHIFT_RSTn`.
pub const POWERQUAD: Periph = Periph { set: 2, bit: 1 << 19 };
/// The Ethernet MAC: `AHBCLKCTRL2` and `PRESETCTRL2` bit 2, NXP's
/// `kCLOCK_Enet` and `kENET_RST_SHIFT_RSTn`.
pub const ENET: Periph = Periph { set: 2, bit: 1 << 2 };
/// FlexCAN0 (`AHBCLKCTRL2.FLEXCAN0`, bit 14, header).
pub const FLEXCAN0: Periph = Periph { set: 2, bit: 1 << 14 };
pub const PORT2: Periph = Periph { set: 0, bit: 1 << 15 };
pub const PORT3: Periph = Periph { set: 0, bit: 1 << 16 };
pub const PORT4: Periph = Periph { set: 0, bit: 1 << 17 };
pub const ADC0: Periph = Periph { set: 1, bit: 1 << 3 };
pub const VREF: Periph = Periph { set: 3, bit: 1 << 19 };

/// I3C `index`'s gate and reset: `AHBCLKCTRL3` bits 0 and 1 (header).
pub const fn i3c(index: usize) -> Periph {
    Periph { set: 3, bit: 1 << index }
}
pub const RTC: Periph = Periph { set: 1, bit: 1 << 6 };

/// LP_FLEXCOMM `index`'s gate and reset: `AHBCLKCTRL1` bits 11 to 20
/// for LP_FLEXCOMM 0 to 9 (`SYSCON_AHBCLKCTRL1_FC4_MASK` is 0x8000).
pub const fn flexcomm(index: usize) -> Periph {
    Periph { set: 1, bit: 1 << (11 + index) }
}

/// LP_FLEXCOMM `index`'s register block: 0 to 3 from 0x4009_2000, 4 to
/// 9 from 0x400B_4000, 0x1000 apart (the `LP_FLEXCOMMn_BASE_NS` lines
/// of the header).
pub const fn flexcomm_base(index: usize) -> usize {
    if index < 4 {
        0x4009_2000 + index * 0x1000
    } else {
        0x400B_4000 + (index - 4) * 0x1000
    }
}

/// The inverse: which LP_FLEXCOMM a block address belongs to (a board
/// tree names the console by address).
pub const fn flexcomm_index(base: usize) -> usize {
    if base < 0x400B_4000 {
        (base - 0x4009_2000) / 0x1000
    } else {
        4 + (base - 0x400B_4000) / 0x1000
    }
}

/// Ungate the clock and release the reset.
pub fn enable(p: Periph) {
    set(AHBCLKCTRLSET + p.set * 4, p.bit);
    set(PRESETCTRLCLR + p.set * 4, p.bit);
}

/// Hold the peripheral in reset again, clock still running: for a
/// block a driver brings up and puts back.
pub fn hold_in_reset(p: Periph) {
    set(PRESETCTRLSET + p.set * 4, p.bit);
}

/// `(clocked, in reset)` as the two registers stand.
pub fn state(p: Periph) -> (bool, bool) {
    (
        reg(AHBCLKCTRL0 + p.set * 4) & p.bit != 0,
        reg(PRESETCTRL0 + p.set * 4) & p.bit != 0,
    )
}

/// Which clock feeds an LP_FLEXCOMM's fractional rate divider.
/// `FCCLKSEL[n].SEL`: 2 is the 12 MHz FRO, the value NXP's
/// `kFRO12M_to_FLEXCOMM4` carries; the FRO_HF and PLL choices exist
/// but are not yet used here.
#[derive(Clone, Copy)]
pub enum FlexcommClock {
    Fro12M = 2,
    /// `fro_hf_div`: FRO_HF through `FROHFDIV` (0x388), which the ROM
    /// leaves at divide-by-one and running (reads 0, MEASURED), so
    /// this is FRO_HF's own 48 MHz unless the divider is changed.
    FroHfDiv = 3,
}

const FROHFDIV: usize = SYSCON + 0x388;

/// What `FlexcommClock::FroHfDiv` runs at now.
pub fn fro_hf_div_hz() -> u32 {
    let d = reg(FROHFDIV);
    if d & CLKDIV_HALT != 0 {
        return 0;
    }
    fro_hf_hz() / ((d & 0xFF) + 1)
}

/// Feed LP_FLEXCOMM `index` from `clock`, through an undivided and
/// un-halted divider. The divider word is written the way NXP's
/// driver writes it: reset first, then the divisor.
/// `FLEXCAN0CLKSEL` at 0x5A0 and `FLEXCAN0CLKDIV` at 0x5A4, then the
/// same pair for FLEXCAN1 at 0x5A8 (header). The selector: 1 PLL0,
/// 2 CLKIN, 3 FRO_HF, 5 PLL1_clk0, 6 USB PLL; 0, 4 and 7 no clock.
const FLEXCANCLKSEL: usize = SYSCON + 0x5A0;
const FLEXCANCLKDIV: usize = SYSCON + 0x5A4;
pub const FLEXCAN_CLK_FRO_HF: u32 = 3;

/// Feed FlexCAN `index` from `sel`, divided by `div` (1 to 256), with
/// the divider held in reset while the source changes.
pub fn flexcan_clock(index: usize, sel: u32, div: u32) {
    set(FLEXCANCLKDIV + index * 8, CLKDIV_RESET | CLKDIV_HALT);
    set(FLEXCANCLKSEL + index * 8, sel & 7);
    set(FLEXCANCLKDIV + index * 8, div.clamp(1, 256) - 1);
}

pub fn flexcomm_clock(index: usize, clock: FlexcommClock) {
    set(FLEXCOMMCLKDIV + index * 4, CLKDIV_RESET | CLKDIV_HALT);
    set(FCCLKSEL + index * 4, clock as u32);
    set(FLEXCOMMCLKDIV + index * 4, 0);
}

/// The main clock the SCG reports it is running (`CSR.SCS`).
pub fn main_select() -> u32 {
    (reg(SCG_CSR) & SCS_MASK) >> SCS_SHIFT
}

/// The AHB divider's divisor minus one (`AHBCLKDIV.DIV`).
pub fn ahb_div() -> u32 {
    reg(AHBCLKDIV) & 0xFF
}

/// FRO_HF's frequency by its range bit, whether or not it runs.
pub fn fro_hf_hz() -> u32 {
    if reg(SCG_FIRCCFG) & FIRCCFG_RANGE_144M != 0 {
        FRO_HF_144M_HZ
    } else {
        FRO_HF_48M_HZ
    }
}

/// The core clock decoded from the selectors, or `None` for a source
/// this driver cannot yet put a number to (the PLLs, the crystal).
pub fn cpu_hz() -> Option<u32> {
    let main = match main_select() {
        SCS_FRO12M => FRO12M_HZ,
        SCS_FRO_HF => fro_hf_hz(),
        SCS_PLL0 => pll0_hz()?,
        _ => return None,
    };
    Some(main / (ahb_div() + 1))
}

/// PLL0's output as its registers describe it: input over N, times
/// M, over 2P (NXP's `CLOCK_GetPll0OutFreq`, the integer-M case; the
/// spread-spectrum M is not decoded). `None` while it is off or
/// unlocked, or fed from a source this driver cannot put a number to.
pub fn pll0_hz() -> Option<u32> {
    let csr = reg(SCG_APLLCSR);
    if csr & (APLLCSR_PWREN | APLLCSR_CLKEN | APLLCSR_LOCK) != (APLLCSR_PWREN | APLLCSR_CLKEN | APLLCSR_LOCK) {
        return None;
    }
    let ctrl = reg(SCG_APLLCTRL);
    let input = match (ctrl >> APLLCTRL_SOURCE_SHIFT) & 0x3 {
        APLL_SOURCE_FRO_HF => fro_hf_hz(),
        _ => return None,
    };
    let n = if ctrl & APLLCTRL_BYPASSPREDIV != 0 { 1 } else { (reg(SCG_APLLNDIV) & 0xFF).max(1) };
    let m = reg(SCG_APLLMDIV) & 0xFFFF;
    let p = if ctrl & APLLCTRL_BYPASSPOSTDIV != 0 {
        1
    } else {
        let pdiv = (reg(SCG_APLLPDIV) & 0x1F).max(1);
        if ctrl & APLLCTRL_BYPASSPOSTDIV2 != 0 { pdiv } else { 2 * pdiv }
    };
    Some(((input as u64 / n as u64) * m as u64 / p as u64) as u32)
}

/// The tree as the registers say it, for `/dev/clk`.
pub struct ClockTree {
    pub scs: u32,
    pub ahb_div: u32,
    pub rwsc: u32,
    pub fro_hf_hz: u32,
    pub crystal_ready: bool,
    pub pll0_hz: Option<u32>,
    pub pll0_powered: bool,
    pub pll0_locked: bool,
    pub coreldo_lvl: u32,
    pub dcdc_lvl: u32,
    pub sram_vsm: u32,
}

impl ClockTree {
    pub fn read() -> ClockTree {
        let csr = reg(SCG_APLLCSR);
        let cfg = reg(SPC_ACTIVE_CFG);
        ClockTree {
            scs: main_select(),
            ahb_div: ahb_div(),
            rwsc: flash_wait_states_now(),
            fro_hf_hz: fro_hf_hz(),
            crystal_ready: crystal_ready(),
            pll0_hz: pll0_hz(),
            pll0_powered: csr & APLLCSR_PWREN != 0,
            pll0_locked: csr & APLLCSR_LOCK != 0,
            coreldo_lvl: (cfg & ACTIVE_CFG_CORELDO_VDD_LVL_MASK) >> ACTIVE_CFG_CORELDO_VDD_LVL_SHIFT,
            dcdc_lvl: (cfg & ACTIVE_CFG_DCDC_VDD_LVL_MASK) >> ACTIVE_CFG_DCDC_VDD_LVL_SHIFT,
            sram_vsm: reg(SPC_SRAMCTL) & SPC_SRAMCTL_VSM_MASK,
        }
    }

    pub fn cpu_hz(&self) -> Option<u32> {
        cpu_hz()
    }
}

/// Whether the crystal oscillator reports itself valid.
pub fn crystal_ready() -> bool {
    reg(SCG_SOSCCSR) & SOSCCSR_SOSCVLD != 0
}

/// Start the crystal oscillator on `hz` (NXP's `CLOCK_SetupExtClocking`:
/// range by frequency, `EREFS` for a crystal rather than an external
/// clock, the SCG's LDO on, the clock monitor on, then wait for valid).
/// Returns whether it came up; the board's crystal is 24 MHz
/// (`BOARD_XTAL0_CLK_HZ`), range 1.
pub fn crystal_start(hz: u32) -> bool {
    if crystal_ready() {
        return true;
    }
    let range = match hz {
        16_000_000..=19_999_999 => 0,
        20_000_000..=29_999_999 => 1,
        30_000_000..=49_999_999 => 2,
        50_000_000..=65_999_999 => 3,
        _ => return false,
    };
    if reg(SCG_SOSCCSR) & SOSCCSR_LK != 0 {
        return false;
    }
    set(SCG_SOSCCSR, SOSCCSR_SOSCERR);
    set(SCG_LDOCSR, reg(SCG_LDOCSR) | LDOCSR_LDOEN);
    set(SCG_SOSCCFG, SOSCCFG_EREFS | (range << SOSCCFG_RANGE_SHIFT));
    set(SCG_SOSCCSR, reg(SCG_SOSCCSR) & !SOSCCSR_LK);
    set(SCG_SOSCCSR, reg(SCG_SOSCCSR) | SOSCCSR_SOSCCM | SOSCCSR_SOSCEN);
    spin(crystal_ready)
}

/// The SPC's regulators to the over-drive level and the SRAM to its
/// matching voltage, the order NXP's `BOARD_BootClockPLL150M` uses,
/// each write waiting for the controller's BUSY to clear. Returns
/// false if the SRAM voltage request is never acknowledged.
fn spc_over_drive() -> bool {
    if !spin(|| reg(SPC_SC) & SPC_SC_BUSY == 0) {
        return false;
    }
    let cfg = reg(SPC_ACTIVE_CFG);
    set(SPC_ACTIVE_CFG, (cfg & !ACTIVE_CFG_DCDC_VDD_LVL_MASK) | (VDD_LVL_OVER << ACTIVE_CFG_DCDC_VDD_LVL_SHIFT));
    if !spin(|| reg(SPC_SC) & SPC_SC_BUSY == 0) {
        return false;
    }
    let cfg = reg(SPC_ACTIVE_CFG);
    set(SPC_ACTIVE_CFG, (cfg & !ACTIVE_CFG_CORELDO_VDD_LVL_MASK) | (VDD_LVL_OVER << ACTIVE_CFG_CORELDO_VDD_LVL_SHIFT));
    if !spin(|| reg(SPC_SC) & SPC_SC_BUSY == 0) {
        return false;
    }
    set(SPC_SRAMCTL, (reg(SPC_SRAMCTL) & !SPC_SRAMCTL_VSM_MASK) | SRAM_VSM_1V2);
    set(SPC_SRAMCTL, reg(SPC_SRAMCTL) | SPC_SRAMCTL_REQ);
    let ok = spin(|| reg(SPC_SRAMCTL) & SPC_SRAMCTL_ACK != 0);
    set(SPC_SRAMCTL, reg(SPC_SRAMCTL) & !SPC_SRAMCTL_REQ);
    ok
}

/// Run the core at 150 MHz on PLL0 from FRO_HF: 48 MHz over N 8,
/// times M 50, over 2 times P 1 (NXP's `BOARD_BootClockPLL150M`, whose
/// `pll0Setup` this is), through the over-drive voltages and three
/// flash wait states. The order is NXP's: main clock to FRO12M first,
/// voltages up, wait states up, FRO_HF on, the PLL programmed with
/// its latch bits (`CLOCK_SetPLL0Freq`), lock waited for, the monitor
/// off, then the switch. Returns the core clock, or `None` with the
/// core left on whatever it was running before the switch.
pub fn run_on_pll0_150() -> Option<u32> {
    let was = main_select();
    if !select_main(SCS_FRO12M) {
        return None;
    }
    if !spc_over_drive() {
        select_main(was);
        return None;
    }
    set_flash_wait_states(3);
    set(SCG_FIRCCFG, 0);
    set(SCG_FIRCCSR, reg(SCG_FIRCCSR) & !FIRCCSR_LK);
    set(SCG_FIRCCSR, reg(SCG_FIRCCSR) | FIRCCSR_SCLK_PERIPH_EN | FIRCCSR_FCLK_PERIPH_EN | FIRCCSR_FIRCEN);
    if !spin(|| reg(SCG_FIRCCSR) & FIRCCSR_FIRCVLD != 0) {
        return None;
    }
    const N: u32 = 8;
    const M: u32 = 50;
    const P: u32 = 1;
    set(SCG_LDOCSR, reg(SCG_LDOCSR) | LDOCSR_LDOEN);
    set(SCG_APLLCSR, reg(SCG_APLLCSR) & !(APLLCSR_PWREN | APLLCSR_CLKEN));
    set(
        SCG_APLLCTRL,
        (APLL_SOURCE_FRO_HF << APLLCTRL_SOURCE_SHIFT) | (27 << APLLCTRL_SELI_SHIFT) | (13 << APLLCTRL_SELP_SHIFT),
    );
    set(SCG_APLLNDIV, N);
    set(SCG_APLLNDIV, N | APLL_REQ);
    set(SCG_APLLPDIV, P);
    set(SCG_APLLPDIV, P | APLL_REQ);
    set(SCG_APLLMDIV, M);
    set(SCG_APLLMDIV, M | APLL_REQ);
    set(SCG_APLLSSCG0, 0);
    set(SCG_APLLSSCG1, 0);
    // The lock time, in cycles of the reference (input over N):
    // 500 us of it plus 300, NXP's formula.
    set(SCG_TRIM_LOCK, TRIM_LOCK_UNLOCK_KEY);
    set(SCG_APLLLOCK_CNFG, (FRO_HF_48M_HZ / N) / 2000 + 300);
    set(SCG_APLLCSR, reg(SCG_APLLCSR) | APLLCSR_PWREN | APLLCSR_CLKEN);
    if !spin(|| reg(SCG_APLLCSR) & APLLCSR_LOCK != 0) {
        return None;
    }
    set(SCG_APLLCSR, reg(SCG_APLLCSR) & !(APLLCSR_CM | APLLCSR_CMRE));
    if !select_main(SCS_PLL0) {
        return None;
    }
    set(AHBCLKDIV, 0);
    cpu_hz()
}

/// The flash read wait states for a core clock, from NXP's
/// `CLOCK_SetFLASHAccessCyclesForFreq`: 0 to 36 MHz, 1 to 64, 2 to
/// 100, and 3 to 150 in over-drive only. Above 100 MHz at the
/// mid-drive voltage the ROM leaves the core at is refused.
pub fn flash_wait_states(hz: u32, over_drive: bool) -> Option<u32> {
    match hz {
        0..=36_000_000 => Some(0),
        36_000_001..=64_000_000 => Some(1),
        64_000_001..=100_000_000 => Some(2),
        100_000_001..=150_000_000 if over_drive => Some(3),
        _ => None,
    }
}

fn set_flash_wait_states(n: u32) {
    set(FMU_FCTRL, (reg(FMU_FCTRL) & !FCTRL_RWSC_MASK) | (n & FCTRL_RWSC_MASK));
}

/// The flash controller's current read wait-state count.
pub fn flash_wait_states_now() -> u32 {
    reg(FMU_FCTRL) & FCTRL_RWSC_MASK
}

/// Start FRO_HF at 48 MHz (NXP's `CLOCK_SetupFROHFClocking`) and
/// select it as the main clock, wait states first. Returns the core
/// clock on success; on any failure the core stays where it was.
///
/// 48 MHz is the range the ROM leaves the FRO in and the frequency
/// NXP's `BOARD_BootClockFROHF48M` runs this board at, all at the
/// default voltages; 144 MHz and PLL0 wait for the SPC's over-drive
/// voltage sequence to be proven on the board.
pub fn run_on_fro_hf_48() -> Option<u32> {
    set(SCG_FIRCCFG, 0);
    set(SCG_FIRCCSR, reg(SCG_FIRCCSR) & !FIRCCSR_LK);
    set(SCG_FIRCCSR, reg(SCG_FIRCCSR) | FIRCCSR_SCLK_PERIPH_EN);
    set(SCG_FIRCCSR, reg(SCG_FIRCCSR) | FIRCCSR_FCLK_PERIPH_EN);
    set(SCG_FIRCCSR, reg(SCG_FIRCCSR) | FIRCCSR_FIRCEN);
    if !spin(|| reg(SCG_FIRCCSR) & FIRCCSR_FIRCVLD != 0) {
        return None;
    }
    let hz = FRO_HF_48M_HZ / (ahb_div() + 1);
    set_flash_wait_states(flash_wait_states(hz, false)?);
    if !select_main(SCS_FRO_HF) {
        return None;
    }
    Some(hz)
}

/// Request main clock source `scs` and wait for the SCG to confirm it.
fn select_main(scs: u32) -> bool {
    set(SCG_RCCR, (reg(SCG_RCCR) & !SCS_MASK) | (scs << SCS_SHIFT));
    spin(|| main_select() == scs)
}

fn spin(ok: impl Fn() -> bool) -> bool {
    for _ in 0..1_000_000u32 {
        if ok() {
            return true;
        }
    }
    false
}

/// Disable the automatic clock gating of the RAMA and RAMX
/// controllers, the two the boot ROM leaves gating (it overrides RAMB
/// to RAMH itself: `AUTOCLKGATEOVERRIDE` reads 0xFFFF at hand-over,
/// `AUTOCLKGATEOVERRIDEC` zero, MEASURED). With gating and ECC both on,
/// a RAMA byte store is lost when the thread's stack is in RAMA and an
/// exclusive store to RAMA has happened: the kernel's thread table
/// caught it as a Ready thread with no ready bit (MEASURED, every
/// time; NXP's ERR051379 describes the same clock-gating-plus-ECC
/// combination for misaligned reads). Returns what the override
/// register held before.
pub fn sram_gating_off() -> u32 {
    let before = reg(AUTOCLKGATEOVERRIDEC);
    set(AUTOCLKGATEOVERRIDEC, before | AUTOCLKGATEOVERRIDEC_RAMA | AUTOCLKGATEOVERRIDEC_RAMX);
    before
}

/// `AHBCLKCTRL0` bits 2 to 8 clock the main SRAM blocks RAMB to RAMH
/// (NXP's `kCLOCK_Sram1` to `kCLOCK_Sram7`; RAMA has no gate). The ROM
/// hands over with all seven on (MEASURED; they were the first suspect
/// when RAMH bus-faulted, see the board README's RAMH trap, and they
/// were innocent). Kept as a guard so a block is never found off by a
/// later boot path; returns the gates that were off.
pub fn sram_clocks_on() -> u32 {
    const SRAM_GATES: u32 = 0x7F << 2;
    let before = reg(AHBCLKCTRL0);
    set(AHBCLKCTRLSET, SRAM_GATES);
    !before & SRAM_GATES
}

/// `(AUTOCLKGATEOVERRIDEC, ECC_ENABLE_CTRL)` as they stand.
pub fn sram_config() -> (u32, u32) {
    (reg(AUTOCLKGATEOVERRIDEC), reg(ECC_ENABLE_CTRL))
}

/// Route the crystal, FRO12M and FRO_HF to the frequency meter
/// (`CLOCK_CTRL`, the bits NXP's meter example sets). Without them
/// the meter waits on a reference that never ticks.
pub fn meter_enable() {
    set(CLOCK_CTRL, reg(CLOCK_CTRL) | CLOCK_CTRL_CLKIN_ENA_FM | CLOCK_CTRL_FRO12MHZ_ENA | CLOCK_CTRL_FRO_HF_ENA);
}

/// Which clock feeds a CTIMER (`CTIMERCLKSEL[n]`, NXP's
/// `k*_to_CTIMERn`).
#[derive(Clone, Copy)]
pub enum CtimerClock {
    Clk1M = 0,
    Pll0 = 1,
    FroHf = 3,
    Fro12M = 4,
}

/// Feed CTIMER `n` from `clock` through an undivided, un-halted
/// divider.
pub fn ctimer_clock(n: usize, clock: CtimerClock) {
    if matches!(clock, CtimerClock::Clk1M) {
        set(CLOCK_CTRL, reg(CLOCK_CTRL) | CLOCK_CTRL_FRO1MHZ_CLK_ENA | CLOCK_CTRL_FRO1MHZ_ENA);
    }
    set(CTIMERCLKDIV + n * 4, CLKDIV_RESET | CLKDIV_HALT);
    set(CTIMERCLKSEL + n * 4, clock as u32);
    set(CTIMERCLKDIV + n * 4, 0);
}

/// Run the watchdog's clock: the 1 MHz clock on and its divider
/// un-halted at one.
pub fn wdt_clock_run() {
    set(CLOCK_CTRL, reg(CLOCK_CTRL) | CLOCK_CTRL_FRO1MHZ_CLK_ENA | CLOCK_CTRL_FRO1MHZ_ENA);
    set(WDT0CLKDIV, CLKDIV_RESET | CLKDIV_HALT);
    set(WDT0CLKDIV, 0);
}

/// Feed I3C `index` from FRO_HF through `div`.
pub fn i3c_clock(index: usize, div: u32) {
    set(I3C_FCLKDIV[index], CLKDIV_RESET | CLKDIV_HALT);
    set(I3C_FCLKSEL[index], I3C_FCLK_FRO_HF);
    set(I3C_FCLKDIV[index], div.max(1) - 1);
}

/// Feed ADC0 from FRO_HF through `div`.
pub fn adc_clock(div: u32) {
    set(ADC0CLKDIV, CLKDIV_RESET | CLKDIV_HALT);
    set(ADC0CLKSEL, ADC0CLK_FRO_HF);
    set(ADC0CLKDIV, div.max(1) - 1);
}

/// `ENETRMIICLKSEL` at 0x5B0 picks where the Ethernet block's RMII
/// reference clock comes from. Zero is "no clock", which is what a
/// board wants when the PHY drives the reference into `ENET0_TX_CLK`
/// instead, and is what NXP's own example selects for this board
/// (`kNONE_to_ENETRMII`).
const ENETRMIICLKSEL: usize = SYSCON + 0x5B0;

pub fn enet_rmii_clock_external() {
    set(ENETRMIICLKSEL, 0);
}

/// `ENET_PHY_INTF_SEL` at 0x5C0, bit 2: which physical interface the
/// MAC drives. It resets to MII, and a board wired for RMII leaves the
/// MAC with no receive clock until this is set: the symptom is that
/// the station-management bus works, the PHY negotiates a link, and
/// then the MAC's DMA soft reset never completes, because that reset
/// needs the interface's clock (MEASURED on the FRDM-MCXN947).
const ENET_PHY_INTF_SEL: usize = SYSCON + 0x5C0;
const PHY_SEL_RMII: u32 = 1 << 2;

pub fn enet_rmii_mode() {
    set(ENET_PHY_INTF_SEL, reg(ENET_PHY_INTF_SEL) | PHY_SEL_RMII);
}

/// Feed FlexSPI from FRO_HF through `div`.
pub fn flexspi_clock(div: u32) {
    set(FLEXSPICLKDIV, CLKDIV_RESET | CLKDIV_HALT);
    set(FLEXSPICLKSEL, FLEXSPICLK_FRO_HF);
    set(FLEXSPICLKDIV, div.max(1) - 1);
}
