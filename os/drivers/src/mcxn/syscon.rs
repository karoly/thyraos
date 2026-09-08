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
const AHBCLKCTRLSET: usize = SYSCON + 0x220;
const PRESETCTRLCLR: usize = SYSCON + 0x140;
/// FCCLKSEL[10] and FLEXCOMMCLKDIV[10], one word per LP_FLEXCOMM.
const FCCLKSEL: usize = SYSCON + 0x2B0;
const FLEXCOMMCLKDIV: usize = SYSCON + 0x850;
const AHBCLKDIV: usize = SYSCON + 0x380;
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
const SCG_CSR: usize = SCG + 0x10;
const SCG_RCCR: usize = SCG + 0x14;
const SCG_FIRCCSR: usize = SCG + 0x300;
const SCG_FIRCCFG: usize = SCG + 0x308;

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

/// Ungate the clock and release the reset.
pub fn enable(p: Periph) {
    set(AHBCLKCTRLSET + p.set * 4, p.bit);
    set(PRESETCTRLCLR + p.set * 4, p.bit);
}

/// Which clock feeds an LP_FLEXCOMM's fractional rate divider.
/// `FCCLKSEL[n].SEL`: 2 is the 12 MHz FRO, the value NXP's
/// `kFRO12M_to_FLEXCOMM4` carries; the FRO_HF and PLL choices exist
/// but are not yet used here.
#[derive(Clone, Copy)]
pub enum FlexcommClock {
    Fro12M = 2,
}

/// Feed LP_FLEXCOMM `index` from `clock`, through an undivided and
/// un-halted divider. The divider word is written the way NXP's
/// driver writes it: reset first, then the divisor.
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
        _ => return None,
    };
    Some(main / (ahb_div() + 1))
}

/// The flash read wait states for a core clock, from NXP's
/// `CLOCK_SetFLASHAccessCyclesForFreq` at the mid-drive voltage the
/// ROM leaves the core at: 0 to 36 MHz, 1 to 64, 2 to 100. Faster
/// needs the over-drive voltage and is refused.
pub fn flash_wait_states(hz: u32) -> Option<u32> {
    match hz {
        0..=36_000_000 => Some(0),
        36_000_001..=64_000_000 => Some(1),
        64_000_001..=100_000_000 => Some(2),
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
    set_flash_wait_states(flash_wait_states(hz)?);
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

/// `(AUTOCLKGATEOVERRIDEC, ECC_ENABLE_CTRL)` as they stand.
pub fn sram_config() -> (u32, u32) {
    (reg(AUTOCLKGATEOVERRIDEC), reg(ECC_ENABLE_CTRL))
}
