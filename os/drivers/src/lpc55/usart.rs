//! A Flexcomm as a USART, with its FIFOs.
//!
//! A Flexcomm is one block that can be a USART, SPI, I2C or I2S, and
//! it is nothing until `PSELID` says which (1 is USART). The USART
//! registers sit at the block's base and the FIFO registers 0xE00
//! above it; every offset and bit here is from `USART_Type` and the
//! `USART_*_MASK` lines of NXP's header.
//!
//! The baud rate is `f_clk / ((OSR + 1) * (BRG + 1))`. With the 12 MHz
//! FRO feeding the block, 8x oversampling and a divisor of 13 lands
//! 115200 within 0.2 %, which is what the search below finds on its
//! own; it is written as a search so another clock or rate gets the
//! same care without anyone redoing the arithmetic.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{SerialRx, SerialTx};

const CFG: usize = 0x000;
const BRG: usize = 0x020;
const OSR: usize = 0x028;
const FIFOCFG: usize = 0xE00;
const FIFOSTAT: usize = 0xE04;
const FIFOTRIG: usize = 0xE08;
const FIFOINTENSET: usize = 0xE10;
const FIFOWR: usize = 0xE20;
const FIFORD: usize = 0xE30;
const PSELID: usize = 0xFF8;

const PSELID_USART: u32 = 1;
const CFG_ENABLE: u32 = 1 << 0;
/// DATALEN [3:2]: 0 is 7 bits, 1 is 8, 2 is 9.
const CFG_DATALEN_8: u32 = 1 << 2;
const FIFOCFG_ENABLETX: u32 = 1 << 0;
const FIFOCFG_ENABLERX: u32 = 1 << 1;
const FIFOCFG_EMPTYTX: u32 = 1 << 16;
const FIFOCFG_EMPTYRX: u32 = 1 << 17;
const FIFOSTAT_TXNOTFULL: u32 = 1 << 5;
const FIFOSTAT_RXNOTEMPTY: u32 = 1 << 6;
/// Interrupt when the receive FIFO holds more than RXLVL entries;
/// RXLVL = 0 means any byte at all.
const FIFOTRIG_RXLVLENA: u32 = 1 << 1;
const FIFOINTENSET_RXLVL: u32 = 1 << 3;

pub struct Usart {
    base: usize,
}

impl Usart {
    /// # Safety
    /// `base` must be a Flexcomm block that the caller owns.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    fn rd(&self, off: usize) -> u32 {
        unsafe { read_volatile(self.reg(off)) }
    }

    fn wr(&self, off: usize, v: u32) {
        unsafe { write_volatile(self.reg(off), v) }
    }

    /// 8N1 at `baud` from a block clocked at `clk_hz`. The caller has
    /// gated the clock, released the reset and routed the pins.
    pub fn init(&mut self, clk_hz: u32, baud: u32) {
        self.wr(PSELID, PSELID_USART);
        self.wr(FIFOCFG, FIFOCFG_ENABLETX | FIFOCFG_ENABLERX | FIFOCFG_EMPTYTX | FIFOCFG_EMPTYRX);

        // The closest (oversampling, divisor) pair to the rate asked
        // for. OSR holds samples-per-bit minus one and may not go
        // below 4; BRG holds the divisor minus one.
        let mut best = (0u32, 0u32, u32::MAX);
        for osr in 4u32..=15 {
            let samples = osr + 1;
            let div = (clk_hz + samples * baud / 2) / (samples * baud);
            if div == 0 || div > 0x1_0000 {
                continue;
            }
            let actual = clk_hz / (samples * div);
            let err = actual.abs_diff(baud);
            if err < best.2 {
                best = (osr, div - 1, err);
            }
        }
        self.wr(OSR, best.0);
        self.wr(BRG, best.1);
        self.wr(CFG, CFG_ENABLE | CFG_DATALEN_8);
    }

    /// Raise the Flexcomm's interrupt for any received byte.
    pub fn enable_rx_interrupt(&mut self) {
        self.wr(FIFOTRIG, FIFOTRIG_RXLVLENA);
        self.wr(FIFOINTENSET, FIFOINTENSET_RXLVL);
    }
}

impl SerialTx for Usart {
    fn write_byte(&mut self, b: u8) {
        while self.rd(FIFOSTAT) & FIFOSTAT_TXNOTFULL == 0 {}
        self.wr(FIFOWR, b as u32);
    }
}

impl SerialRx for Usart {
    fn read_byte(&mut self) -> Option<u8> {
        (self.rd(FIFOSTAT) & FIFOSTAT_RXNOTEMPTY != 0).then(|| self.rd(FIFORD) as u8)
    }
}
