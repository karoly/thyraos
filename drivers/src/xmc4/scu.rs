//! System Control Unit: the two touches drivers need — ungate a
//! peripheral clock and release its reset.

use core::ptr::write_volatile;

const SCU_BASE: usize = 0x5000_4000;
/// SCU_RESET.PRCLR0 (peripheral reset clear, set 0). VERIFY at bring-up.
const PRCLR0: usize = SCU_BASE + 0x414;
/// SCU_CLK.CGATCLR0 (clock gating clear, set 0). VERIFY at bring-up.
const CGATCLR0: usize = SCU_BASE + 0x728;

pub const PERIPH_USIC0: u32 = 1 << 3;

/// Ungate the clock and release reset for a set-0 peripheral.
pub fn enable(bit: u32) {
    unsafe {
        write_volatile(CGATCLR0 as *mut u32, bit);
        write_volatile(PRCLR0 as *mut u32, bit);
    }
}
