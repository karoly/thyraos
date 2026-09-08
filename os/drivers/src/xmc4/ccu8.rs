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

const S_TCSET: usize = 0x0C;
const S_TC: usize = 0x14;
const S_PSL: usize = 0x18;
const S_PSC: usize = 0x24;
const S_PRS: usize = 0x34;
const S_CR1S: usize = 0x3C;
const S_CR2S: usize = 0x44;
const S_CHC: usize = 0x48;
const S_TIMER: usize = 0x70;

/// Output 0 driven by compare channel 1.
const CHC_OCS1: u32 = 1 << 1;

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

    // The slowest prescaler that still puts a whole period inside 16
    // bits, so the duty resolution is as fine as the frequency allows.
    let mut psc = 0u32;
    while psc < 15 && (module_hz >> psc) / hz.max(1) > 0xffff {
        psc += 1;
    }
    let period = (module_hz >> psc) / hz.max(1);
    if period == 0 || period > 0xffff {
        return 0;
    }

    set(GCTRL, 0);
    // The slice out of idle and the module prescaler running: without
    // the prescaler the slice gets no clock and its timer stays at 0.
    set(GIDLC, (1 << slice_n) | (1 << 8) | (1 << 9));
    set(slice(slice_n) + S_TC, 0); // edge-aligned, counting up
    set(slice(slice_n) + S_PSL, 0); // passive level low
    set(slice(slice_n) + S_PSC, psc);
    set(slice(slice_n) + S_PRS, period - 1);
    set(slice(slice_n) + S_CR1S, 0); // start fully passive
    set(slice(slice_n) + S_CR2S, 0);
    set(slice(slice_n) + S_CHC, CHC_OCS1);
    set(GCSS, 1 << (slice_n * 4)); // commit this slice's shadows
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
    // The output is passive below the compare value and active above
    // it, so the compare value is the ON time directly. Measured off
    // the pad rather than reasoned about: the other way round asked
    // for 25 % and produced 74 %.
    set(slice(slice_n) + S_CR1S, on as u32);
    set(slice(slice_n) + S_CR2S, on as u32);
    set(GCSS, 1 << (slice_n * 4));
}

/// The slice's live counter, for proving it runs.
pub fn timer(slice_n: usize) -> u32 {
    reg(slice(slice_n) + S_TIMER) & 0xffff
}
