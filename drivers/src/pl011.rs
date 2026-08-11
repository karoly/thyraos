//! ARM PL011 UART: polled TX and RX (QEMU virt aarch64 console).
//!
//! QEMU models the PL011 pre-enabled, so no init sequence is needed to get
//! bytes out; real PL011 hardware will want clock/baud setup added here.

use core::ptr;

const DR: usize = 0x00;
const FR: usize = 0x18;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;

pub struct Pl011 {
    base: usize,
}

impl Pl011 {
    /// # Safety
    /// `base` must be the physical/virtual address of a PL011 register block,
    /// mapped device-memory, and not driven concurrently elsewhere.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    pub fn write_byte(&self, b: u8) {
        unsafe {
            // Bounded (the imx7 policy): the console must never be
            // able to hang the whole system; a wedged FIFO drops the
            // byte instead.
            for _ in 0..1_000_000 {
                if ptr::read_volatile(self.reg(FR)) & FR_TXFF == 0 {
                    ptr::write_volatile(self.reg(DR), b as u32);
                    return;
                }
            }
        }
    }

    /// Non-blocking read: one byte from the RX FIFO if available.
    pub fn read_byte(&self) -> Option<u8> {
        unsafe {
            if ptr::read_volatile(self.reg(FR)) & FR_RXFE == 0 {
                Some(ptr::read_volatile(self.reg(DR)) as u8)
            } else {
                None
            }
        }
    }
}
