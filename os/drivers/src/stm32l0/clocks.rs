//! The clock tree, as far as this port needs it.
//!
//! The part wakes on MSI at about 2.1 MHz, which runs a console at a
//! baud rate nothing agrees on and a kernel tick that is mostly
//! overhead. HSI16 is the obvious answer on a board with no crystal for
//! the MCU: 16 MHz, internal, factory-trimmed to about 1 %, and enough
//! for a 115200 console at a division error under half a percent.
//!
//! Nothing here uses the PLL. The part reaches 32 MHz through it, and
//! the extra costs a wait state, a voltage-range check and a lock wait;
//! this is a radio node whose real budget is sleep, not megahertz.
//! When something needs 32 MHz it goes here, with the flash latency
//! and the voltage scaling that come with it.
//!
//! Register offsets and bit positions are ST's own, from the CMSIS
//! device header for the part and RM0367.

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

/// What [`init`] leaves the core running at.
pub const CORE_HZ: u32 = 16_000_000;

const CR: usize = 0x00;
const CFGR: usize = 0x0C;

const CR_HSI16ON: u32 = 1 << 0;
const CR_HSI16RDYF: u32 = 1 << 2;

/// `CFGR.SW`: which oscillator the system clock comes from. 01 is
/// HSI16, and `SWS` reports the same encoding two bits higher.
const CFGR_SW_MASK: u32 = 0b11;
const CFGR_SW_HSI16: u32 = 0b01;
const CFGR_SWS_SHIFT: u32 = 2;

/// Switch the core to HSI16 and return the frequency it now runs at.
///
/// Safe to call with the core already on HSI16 (it re-checks rather
/// than assuming), which is what a warm reset from a debugger leaves.
///
/// No flash wait state is set: the part needs one only above 16 MHz in
/// voltage range 1, and this stops exactly at 16.
pub fn init() -> u32 {
    unsafe {
        let cr = (rcc::BASE + CR) as *mut u32;
        write_volatile(cr, read_volatile(cr) | CR_HSI16ON);
        // Spin bounded rather than forever: a part whose HSI16 never
        // comes ready is broken, and hanging here would say nothing.
        // Falling through leaves the core on MSI, which still runs.
        for _ in 0..100_000 {
            if read_volatile(cr) & CR_HSI16RDYF != 0 {
                break;
            }
        }
        if read_volatile(cr) & CR_HSI16RDYF == 0 {
            return 2_097_000; // MSI range 5, the reset default
        }

        let cfgr = (rcc::BASE + CFGR) as *mut u32;
        write_volatile(cfgr, (read_volatile(cfgr) & !CFGR_SW_MASK) | CFGR_SW_HSI16);
        for _ in 0..100_000 {
            if (read_volatile(cfgr) >> CFGR_SWS_SHIFT) & CFGR_SW_MASK == CFGR_SW_HSI16 {
                return CORE_HZ;
            }
        }
        // Asked for and not granted: report what the hardware says it
        // is doing rather than what was requested, or every timing in
        // the system is quietly wrong by a factor of eight.
        2_097_000
    }
}
