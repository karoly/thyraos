//! System Control Unit: the two touches drivers need — ungate a
//! peripheral clock and release its reset.

use core::ptr::write_volatile;

// Offsets and bit positions per the XMC4700 CMSIS header (verified on
// silicon: wrong values leave the peripheral clock-gated, which reads
// back as 0xFFFF_FFFF and hangs any status poll).
const PRCLR0: usize = 0x5000_4414; // SCU_RESET.PRCLR0
const CGATCLR0: usize = 0x5000_4648; // SCU_CLK.CGATCLR0

pub const PERIPH_VADC: u32 = 1 << 0;
pub const PERIPH_CCU40: u32 = 1 << 2;
pub const PERIPH_CCU41: u32 = 1 << 3;
pub const PERIPH_USIC0: u32 = 1 << 11;
pub const PERIPH_ERU1: u32 = 1 << 16;

/// Ungate the clock and release reset for a set-0 peripheral.
pub fn enable(bit: u32) {
    unsafe {
        write_volatile(CGATCLR0 as *mut u32, bit);
        write_volatile(PRCLR0 as *mut u32, bit);
    }
}
