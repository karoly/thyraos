//! System Control Unit: the two touches drivers need: ungate a
//! peripheral clock and release its reset.

use core::ptr::{read_volatile, write_volatile};

// Offsets and bit positions per the XMC4700 CMSIS header (verified on
// silicon: wrong values leave the peripheral clock-gated, which reads
// back as 0xFFFF_FFFF and hangs any status poll).
const PRCLR0: usize = 0x5000_4414; // SCU_RESET.PRCLR0
const PRCLR1: usize = 0x5000_4420; // SCU_RESET.PRCLR1
const CGATCLR0: usize = 0x5000_4648; // SCU_CLK.CGATCLR0
const CGATCLR1: usize = 0x5000_4654; // SCU_CLK.CGATCLR1
const CGATCLR2: usize = 0x5000_4660; // SCU_CLK.CGATCLR2
const PRCLR2: usize = 0x5000_442C; // SCU_RESET.PRCLR2

pub const PERIPH_VADC: u32 = 1 << 0;
pub const PERIPH_CCU40: u32 = 1 << 2;
pub const PERIPH_CCU41: u32 = 1 << 3;
pub const PERIPH_USIC0: u32 = 1 << 11;
pub const PERIPH_ERU1: u32 = 1 << 16;

/// Peripherals gated by CGATCLR1 / reset by PRCLR1.
pub const PERIPH1_USIC2: u32 = 1 << 8;

/// Peripherals gated by CGATCLR2 (a different register set).
pub const PERIPH2_FCE: u32 = 1 << 6;
pub const PERIPH2_DMA0: u32 = 1 << 4;

/// Ungate the clock and release reset for a set-1 peripheral.
pub fn enable_set1(bit: u32) {
    unsafe {
        write_volatile(CGATCLR1 as *mut u32, bit);
        write_volatile(PRCLR1 as *mut u32, bit);
        let _ = read_volatile(CGATCLR1 as *const u32);
    }
}

/// Ungate a set-2 peripheral (clock only).
pub fn enable_set2(bit: u32) {
    unsafe {
        write_volatile(CGATCLR2 as *mut u32, bit);
        let _ = core::ptr::read_volatile(CGATCLR2 as *const u32);
    }
}

/// Ungate a set-2 peripheral and release its reset. These share a bit
/// position between `CGATCLR2` and `PRCLR2`, so one number does both.
/// The DMA needs it; the FCE happens to come out of reset already,
/// which is why the clock-only form above was enough for it.
pub fn enable_set2_with_reset(bit: u32) {
    unsafe {
        write_volatile(CGATCLR2 as *mut u32, bit);
        write_volatile(PRCLR2 as *mut u32, bit);
        let _ = core::ptr::read_volatile(CGATCLR2 as *const u32);
    }
}

/// Ungate the clock and release reset for a set-0 peripheral.
pub fn enable(bit: u32) {
    unsafe {
        write_volatile(CGATCLR0 as *mut u32, bit);
        write_volatile(PRCLR0 as *mut u32, bit);
        let _ = read_volatile(CGATCLR0 as *const u32);
    }
}
