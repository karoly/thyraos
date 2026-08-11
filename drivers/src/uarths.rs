//! SiFive UARTHS, as found on the Kendryte K210.
//!
//! Not a 16550. There is no line-status register and no FIFO status:
//! readiness is carried in the data registers themselves.
//!
//! | register | offset | meaning |
//! | --- | --- | --- |
//! | `txdata` | `0x00` | write a byte in bits 7:0; bit 31 reads 1 when the transmit FIFO is FULL |
//! | `rxdata` | `0x04` | read a byte from bits 7:0; bit 31 reads 1 when the receive FIFO is EMPTY |
//! | `txctrl` | `0x08` | bit 0 enables the transmitter, bits 18:16 are the watermark |
//! | `rxctrl` | `0x0c` | bit 0 enables the receiver, bits 18:16 are the watermark |
//! | `ie` | `0x10` | bit 0 transmit watermark, bit 1 receive watermark |
//! | `ip` | `0x14` | same bits, pending |
//! | `div` | `0x18` | baud divisor, `clock / baud - 1` |
//!
//! The sense of bit 31 is inverted between the two data registers, so
//! reading it wrong gives a transmitter that never sends or a receiver
//! that reports data forever.
//!
//! Its clock is the CPU clock, not a fixed peripheral clock, so the
//! divisor has to be recomputed whenever the core frequency changes.

use core::ptr::{read_volatile, write_volatile};

const TXDATA: usize = 0x00;
const RXDATA: usize = 0x04;
const TXCTRL: usize = 0x08;
const RXCTRL: usize = 0x0c;
const IE: usize = 0x10;
const DIV: usize = 0x18;

const FULL_OR_EMPTY: u32 = 1 << 31;
const CTRL_ENABLE: u32 = 1 << 0;
const IE_RXWM: u32 = 1 << 1;

pub struct Uarths {
    base: usize,
}

impl Uarths {
    /// # Safety
    /// `base` must be the UARTHS register block, mapped as device
    /// memory and not driven concurrently elsewhere.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    #[inline]
    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    /// Set the baud divisor and enable both directions.
    ///
    /// `clock_hz` is the CPU clock feeding the UART, not a fixed
    /// peripheral clock. Call again after changing the core frequency
    /// or the console turns to noise.
    pub fn init(&self, clock_hz: u32, baud: u32) {
        let div = if baud == 0 { 1 } else { clock_hz / baud };
        unsafe {
            write_volatile(self.reg(DIV), div.saturating_sub(1));
            write_volatile(self.reg(TXCTRL), CTRL_ENABLE);
            write_volatile(self.reg(RXCTRL), CTRL_ENABLE);
        }
    }

    /// Blocking write of one byte.
    pub fn write_byte(&self, b: u8) {
        unsafe {
            // Bounded (the imx7 policy): drop rather than wedge.
            let mut spins = 0u32;
            while read_volatile(self.reg(TXDATA)) & FULL_OR_EMPTY != 0 {
                spins += 1;
                if spins > 1_000_000 {
                    return;
                }
            }
            write_volatile(self.reg(TXDATA), b as u32);
        }
    }

    /// Non-blocking read: one byte if the receive FIFO has any.
    pub fn read_byte(&self) -> Option<u8> {
        let v = unsafe { read_volatile(self.reg(RXDATA)) };
        (v & FULL_OR_EMPTY == 0).then(|| v as u8)
    }

    /// Raise an interrupt when a byte arrives. The controller upstream
    /// still has to route the line.
    pub fn enable_rx_interrupt(&self) {
        unsafe {
            let ie = read_volatile(self.reg(IE));
            write_volatile(self.reg(IE), ie | IE_RXWM);
        }
    }
}
