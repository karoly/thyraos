//! CCU8: hardware PWM.
//!
//! CCU8 is CCU4's bigger sibling: the same 16-bit slices and prescaler,
//! plus a second compare channel and four outputs per slice, which is
//! what makes it the unit for driving anything in complementary pairs.
//! Only the plain single-channel case is here, which is what an LED or
//! a fan wants.
//!
//! Two module-level gates as ever on this part: the peripheral clock
//! (CGATCLR0) *and* the CCU clock domain (`SCU_CLK.CLKSET.CCUCEN`),
//! without which every register reads back zero. The slice then needs
//! its idle bit cleared and the module prescaler started, exactly as
//! [`super::ccu4`] documents; the same two lines, the same trap.
//!
//! Which pin a slice can reach is fixed silicon and lives in the
//! reference manual's port table rather than any header: on this board
//! P5.9, the pin the LED sits on, is `CCU80.OUT20` on ALT3, which is
//! slice 2's first output.

use core::ptr::{read_volatile, write_volatile};

use super::scu;

const CCU80: usize = 0x4002_0000;
const GCTRL: usize = CCU80 + 0x00;
const GIDLC: usize = CCU80 + 0x0C;
const GCSS: usize = CCU80 + 0x10;

/// Slices are 0x100 apart, the first at +0x100.
const fn slice(n: usize) -> usize {
    CCU80 + 0x100 + n * 0x100
}

const S_TCST: usize = 0x08;
const S_TCSET: usize = 0x0C;
const S_TC: usize = 0x14;
const S_PSL: usize = 0x18;
const S_PSC: usize = 0x24;
const S_PR: usize = 0x30;
const S_PRS: usize = 0x34;
const S_CR1S: usize = 0x3C;
const S_CR2S: usize = 0x44;
const S_CHC: usize = 0x48;
const S_TIMER: usize = 0x70;
const S_STC: usize = 0x1B4;

/// `STC.STM`: when a requested shadow transfer actually happens.
///
/// The reset value is 0, "period match **and** one match", and the
/// second half of that is the problem: a transfer landing at one match
/// happens in the middle of a period, so a compare value that changes
/// while the timer is mid-pulse can cut that pulse short or stretch
/// it. At a fixed duty nothing ever transfers and it cannot be seen;
/// while a duty is being swept every update can glitch, which is how a
/// smooth fade acquires visible jumps. 1 is "only in period match",
/// which is what Infineon's own PWM app configures.
const STC_ONLY_PERIOD_MATCH: u32 = 1 << 1;

/// `CHC.OCS1` is an *inversion* selector, not a channel selector:
/// clear connects channel 1's status bit to OUT0, set connects the
/// inverted one. Setting it and then writing the complement of the
/// duty is two wrongs that cancel in the average and leave the polarity
/// of every edge backwards, which is how this driver first passed its
/// own duty measurement.
const CHC_NORMAL: u32 = 0;

const PERIPH_CCU80: u32 = 1 << 7;

/// The CCU clock domain enable, shared with CCU4.
const SCU_CLKSET: usize = 0x5000_4604;
const CCUCEN: u32 = 1 << 4;

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

/// Start `slice_n` as an edge-aligned PWM at roughly `hz`, with the
/// output low for the first part of each period and high for the rest.
///
/// Returns the period in timer counts, which is what [`duty`] takes a
/// fraction of. Zero means the requested frequency does not fit a
/// 16-bit period at any prescaler this picks.
pub fn pwm_up(slice_n: usize, module_hz: u32, hz: u32) -> u16 {
    scu::enable(PERIPH_CCU80);
    set(SCU_CLKSET, CCUCEN);

    // Resolution is chosen to match what the output can express, not
    // to be as fine as the clock allows.
    //
    // Undivided, one count here is 7 ns. A pin and an LED cannot make
    // a 7 ns pulse: measured on this board, an on-time of one count
    // produces nothing at the pad at all and eight counts is already
    // marginal. A fade that walks the duty up from zero therefore
    // spends its darkest stretch asking for pulses that sometimes
    // appear and sometimes do not, which is seen as the LED blinking
    // exactly where it should be dimmest. Every register can be
    // correct and it still happens, because the fault is in what is
    // being asked for.
    //
    // So the prescaler is picked to make one count a pulse the output
    // can actually produce, and the period follows from that. At
    // 144 MHz and 20 kHz this gives about 450 counts a period: fewer
    // brightness steps than the clock could offer, and every one of
    // them real.
    const MIN_COUNT_NS: u32 = 100;
    let mut psc = 0u32;
    while psc < 15 && 1_000_000_000 / (module_hz >> psc).max(1) < MIN_COUNT_NS {
        psc += 1;
    }
    // And still a whole period inside the 16-bit counter.
    while psc < 15 && (module_hz >> psc) / hz.max(1) > 0xffff {
        psc += 1;
    }
    let period = (module_hz >> psc) / hz.max(1);
    if period == 0 || period > 0xffff {
        return 0;
    }

    set(GCTRL, 0);
    set(slice(slice_n) + S_TC, 0); // edge-aligned, counting up
    set(slice(slice_n) + S_PSL, 0); // passive level low
    set(slice(slice_n) + S_PSC, psc);
    set(slice(slice_n) + S_PRS, period - 1);
    set(slice(slice_n) + S_CR1S, period); // start fully passive
    set(slice(slice_n) + S_CR2S, period);
    set(slice(slice_n) + S_CHC, CHC_NORMAL);
    set(slice(slice_n) + S_STC, STC_ONLY_PERIOD_MATCH);
    set(GCSS, 1 << (slice_n * 4)); // commit this slice's shadows
    // Idle removed after the slice is configured and the prescaler
    // started, which is the order the application note gives (AP32288,
    // 1.10.1) and the order Infineon's own examples use. `SPRB` is bit
    // 8 on both CCU4 and CCU8; the neighbouring bit this used to set
    // as well is defined on neither.
    set(GIDLC, (1 << slice_n) | (1 << 8));
    set(slice(slice_n) + S_TCSET, 1);
    period as u16
}

/// Set the mark-to-space ratio, `on` counts out of `period`.
///
/// The compare value goes to the shadow register and takes effect at
/// the next period boundary, so changing it never produces a runt
/// pulse.
pub fn duty(slice_n: usize, period: u16, on: u16) {
    let on = on.min(period);
    // Counting up from zero, channel 1's status bit is passive below
    // the compare value and active above it, so the compare value is
    // the OFF time and the output is active for the rest of the
    // period. Channel 2 drives OUT2/OUT3, which nothing here uses, but
    // it is kept in step so a board that routes them gets the same
    // shape rather than a stale one.
    set(slice(slice_n) + S_CR1S, (period - on) as u32);
    set(slice(slice_n) + S_CR2S, (period - on) as u32);
    set(GCSS, 1 << (slice_n * 4));
}

/// The slice's live counter, for proving it runs.
pub fn timer(slice_n: usize) -> u32 {
    reg(slice(slice_n) + S_TIMER) & 0xffff
}

/// Whether the slice's timer run bit is set, from the hardware rather
/// than from whoever last thought they started it.
pub fn running(slice_n: usize) -> bool {
    reg(slice(slice_n) + S_TCST) & 1 != 0
}

/// The period the slice is actually counting to, in counts, or zero
/// if it is not running. `PR` holds period minus one.
pub fn period(slice_n: usize) -> u16 {
    if !running(slice_n) {
        return 0;
    }
    ((reg(slice(slice_n) + S_PR) & 0xffff) + 1) as u16
}
