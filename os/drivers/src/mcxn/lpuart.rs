//! An LP_FLEXCOMM as an LPUART, with its FIFOs.
//!
//! An LP_FLEXCOMM is one block that can be an LPUART, LPSPI or LPI2C,
//! and it is nothing until `PSELID` (at +0xFF8) says which; 1 is the
//! LPUART, per NXP's `LP_FLEXCOMM_PERIPH_LPUART`. The LPUART's own
//! registers sit at the block's base; every offset and bit here is
//! from `LPUART_Type` and the `LPUART_*_MASK` lines of NXP's header.
//!
//! The baud rate is `f_clk / ((OSR + 1) * SBR)`, with OSR the samples
//! per bit minus one (3 to 31; below 7 the receiver must sample on
//! both edges, `BAUD.BOTHEDGE`). With the 12 MHz FRO feeding the
//! block, 26 samples and a divisor of 4 land 115200 within 0.2 %
//! (OSR 25, SBR 4, what the board prints at boot), which is what the
//! search below finds on its own; it is written as a search so
//! another clock or rate gets the same care without anyone redoing
//! the arithmetic.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{SerialRx, SerialTx};

const GLOBAL: usize = 0x08;
const BAUD: usize = 0x10;
const STAT: usize = 0x14;
const CTRL: usize = 0x18;
const DATA: usize = 0x1C;
const FIFO: usize = 0x28;
const WATER: usize = 0x2C;
const PSELID: usize = 0xFF8;

const PSELID_LPUART: u32 = 1;
const GLOBAL_RST: u32 = 1 << 1;
const BAUD_SBR_MASK: u32 = 0x1FFF;
const BAUD_BOTHEDGE: u32 = 1 << 17;
const BAUD_OSR_SHIFT: u32 = 24;
/// `STAT`: TDRE bit 23 (room to transmit), RDRF bit 21 (data to
/// read), and the receiver's sticky error flags, written back to
/// clear. An overrun left standing stops the receiver.
const STAT_TDRE: u32 = 1 << 23;
const STAT_RDRF: u32 = 1 << 21;
const STAT_OR: u32 = 1 << 19;
const STAT_NF: u32 = 1 << 18;
const STAT_FE: u32 = 1 << 17;
const STAT_PF: u32 = 1 << 16;
const STAT_ERRORS: u32 = STAT_OR | STAT_NF | STAT_FE | STAT_PF;
const CTRL_RE: u32 = 1 << 18;
const CTRL_TE: u32 = 1 << 19;
const CTRL_RIE: u32 = 1 << 21;
/// `DATA.RXEMPT`: the read returned nothing, not a byte of zero.
const DATA_RXEMPT: u32 = 1 << 12;
const FIFO_RXFE: u32 = 1 << 3;
const FIFO_TXFE: u32 = 1 << 7;
const FIFO_RXFLUSH: u32 = 1 << 14;
const FIFO_TXFLUSH: u32 = 1 << 15;
/// The FIFO's own sticky flags, underflow and overflow, written back
/// to clear.
const FIFO_RXUF: u32 = 1 << 16;
const FIFO_TXOF: u32 = 1 << 17;

pub struct Lpuart {
    base: usize,
}

impl Lpuart {
    /// # Safety
    /// `base` must be an LP_FLEXCOMM block that the caller owns.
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
        self.wr(PSELID, PSELID_LPUART);
        // A software reset of the LPUART itself, then the FIFOs on
        // with whatever they held flushed; watermarks at zero, so
        // TDRE means "empty" and RDRF means "any byte at all".
        self.wr(GLOBAL, GLOBAL_RST);
        self.wr(GLOBAL, 0);
        self.wr(CTRL, 0);

        // The closest (samples, divisor) pair to the rate asked for,
        // the finer sampling winning a tie; SBR is 13 bits.
        let mut best = (0u32, 0u32, u32::MAX);
        for osr in (3u32..=31).rev() {
            let samples = osr + 1;
            let div = (clk_hz + samples * baud / 2) / (samples * baud);
            if div == 0 || div > BAUD_SBR_MASK {
                continue;
            }
            let actual = clk_hz / (samples * div);
            let err = actual.abs_diff(baud);
            if err < best.2 {
                best = (osr, div, err);
            }
        }
        let (osr, sbr, _) = best;
        let both = if osr < 7 { BAUD_BOTHEDGE } else { 0 };
        self.wr(BAUD, (osr << BAUD_OSR_SHIFT) | both | sbr);

        self.wr(WATER, 0);
        self.wr(FIFO, FIFO_TXFE | FIFO_RXFE | FIFO_TXFLUSH | FIFO_RXFLUSH | FIFO_RXUF | FIFO_TXOF);
        self.wr(STAT, STAT_ERRORS);
        self.wr(CTRL, CTRL_TE | CTRL_RE);
    }

    /// Raise the LP_FLEXCOMM's interrupt for any received byte.
    pub fn enable_rx_interrupt(&mut self) {
        self.wr(CTRL, self.rd(CTRL) | CTRL_RIE);
    }

    /// `(OSR, SBR)` as programmed, for the boot log.
    pub fn divisors(&self) -> (u32, u32) {
        let b = self.rd(BAUD);
        (b >> BAUD_OSR_SHIFT & 0x1F, b & BAUD_SBR_MASK)
    }
}

impl SerialTx for Lpuart {
    fn write_byte(&mut self, b: u8) {
        while self.rd(STAT) & STAT_TDRE == 0 {}
        self.wr(DATA, b as u32);
    }
}

impl SerialRx for Lpuart {
    fn read_byte(&mut self) -> Option<u8> {
        let stat = self.rd(STAT);
        if stat & STAT_ERRORS != 0 {
            self.wr(STAT, stat & STAT_ERRORS);
        }
        if stat & STAT_RDRF == 0 {
            return None;
        }
        let d = self.rd(DATA);
        (d & DATA_RXEMPT == 0).then_some(d as u8)
    }
}
