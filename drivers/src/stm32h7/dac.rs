//! DAC1: two 12-bit channels on fixed pads (OUT1 = PA4, OUT2 = PA5),
//! output buffer on, software-triggered by direct holding-register
//! writes. The caller puts the pad in analog mode; on the DISCO both
//! pads are free, which lets `dac` prove the converter by reading the
//! same pad back through ADC12 without any wiring.

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const DAC1: usize = 0x4000_7400;

const CR: usize = DAC1 + 0x00;
const DHR12R1: usize = DAC1 + 0x08;
const DHR12R2: usize = DAC1 + 0x14;
const DOR1: usize = DAC1 + 0x2C;
const DOR2: usize = DAC1 + 0x30;

pub struct Dac(());

impl Dac {
    pub fn new() -> Dac {
        rcc::enable(rcc::APB1LENR, 29); // DAC12EN
        Dac(())
    }

    /// Enable channel 1 or 2 (mode: buffered, external pin, the MCR
    /// reset default), then give the buffer its wake-up time.
    pub fn enable(&mut self, ch: u8) {
        let en = if ch == 2 { 1 << 16 } else { 1 };
        unsafe {
            write_volatile(CR as *mut u32, read_volatile(CR as *const u32) | en);
        }
        for _ in 0..20_000 {
            core::hint::spin_loop(); // t_WAKEUP ≈ 7 µs, be generous
        }
    }

    /// Set the 12-bit output code (no trigger configured, so the holding
    /// register transfers to the output on the next APB clock).
    pub fn set(&mut self, ch: u8, code: u16) {
        let dhr = if ch == 2 { DHR12R2 } else { DHR12R1 };
        unsafe { write_volatile(dhr as *mut u32, (code & 0xFFF) as u32) };
    }

    /// The code currently driving the output.
    pub fn output(&self, ch: u8) -> u16 {
        let dor = if ch == 2 { DOR2 } else { DOR1 };
        (unsafe { read_volatile(dor as *const u32) } & 0xFFF) as u16
    }
}
