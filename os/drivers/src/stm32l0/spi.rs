//! SPI master, blocking, eight bits at a time.
//!
//! **This is not the SPI block the rest of this family carries.** ST's
//! header for the L053 has `CR1.DFF` and neither `CR2.DS` nor
//! `CR2.FRXTH`, which is the older peripheral: the frame size lives in
//! CR1, there is no receive FIFO, and the newer generation's setup code
//! would write reserved bits and leave the frame size wrong. Checked
//! against `stm32l053xx.h` rather than assumed from a sibling part.
//!
//! Blocking because the one device on this bus is a radio being asked
//! for a register, and a transfer is a handful of bytes at megahertz
//! rates. A DMA path belongs with the packet FIFO, when there is one.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{BusError, SpiBus};

const CR1: usize = 0x00;
const CR2: usize = 0x04;
const SR: usize = 0x08;
const DR: usize = 0x0C;

const CR1_CPHA: u32 = 1 << 0;
const CR1_CPOL: u32 = 1 << 1;
const CR1_MSTR: u32 = 1 << 2;
const CR1_BR_SHIFT: u32 = 3;
const CR1_SPE: u32 = 1 << 6;
const CR1_SSI: u32 = 1 << 8;
const CR1_SSM: u32 = 1 << 9;

const SR_RXNE: u32 = 1 << 0;
const SR_TXE: u32 = 1 << 1;
const SR_BSY: u32 = 1 << 7;

/// Clock divider, as `CR1.BR`: the bus runs at the peripheral clock
/// divided by two to the power of `BR + 1`.
#[derive(Clone, Copy)]
pub enum Div {
    By2 = 0,
    By4 = 1,
    By8 = 2,
    By16 = 3,
    By32 = 4,
    By64 = 5,
    By128 = 6,
    By256 = 7,
}

/// Clock polarity and phase, in the usual numbering.
#[derive(Clone, Copy)]
pub enum Mode {
    /// Idle low, sample on the rising edge. What the S2-LP wants.
    Mode0,
    Mode1,
    Mode2,
    Mode3,
}

pub struct Spi {
    base: usize,
}

impl Spi {
    /// # Safety
    /// `base` must be an SPI register block on this part with its bus
    /// clock enabled, and not driven concurrently from elsewhere.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    /// Master, eight-bit frames, MSB first, chip select in software.
    ///
    /// Software chip select is not a convenience here: the alternative
    /// drops the master into slave mode the moment NSS reads low, and
    /// this board's chip selects are ordinary GPIOs anyway. SSM with
    /// SSI held high is what keeps the peripheral a master.
    pub fn init(&self, mode: Mode, div: Div) {
        let (cpol, cpha) = match mode {
            Mode::Mode0 => (0, 0),
            Mode::Mode1 => (0, CR1_CPHA),
            Mode::Mode2 => (CR1_CPOL, 0),
            Mode::Mode3 => (CR1_CPOL, CR1_CPHA),
        };
        unsafe {
            write_volatile(self.reg(CR1), 0); // disable before reconfiguring
            write_volatile(self.reg(CR2), 0); // no DMA, no interrupts, no SSOE
            let cr1 = cpol
                | cpha
                | CR1_MSTR
                | ((div as u32) << CR1_BR_SHIFT)
                | CR1_SSM
                | CR1_SSI;
            write_volatile(self.reg(CR1), cr1);
            write_volatile(self.reg(CR1), cr1 | CR1_SPE);
        }
    }

    /// Clock out one byte and return the one clocked in. Full duplex is
    /// the only kind there is: every SPI transfer exchanges.
    ///
    /// The loops are bounded. A bus whose clock is not running (the
    /// peripheral's clock gate still shut, most often) would otherwise
    /// hang the caller with nothing to show for it; this returns the
    /// idle 0xFF a floating MISO reads as, and the caller's own sanity
    /// check catches it.
    pub fn transfer(&self, out: u8) -> u8 {
        unsafe {
            for _ in 0..100_000 {
                if read_volatile(self.reg(SR)) & SR_TXE != 0 {
                    break;
                }
            }
            write_volatile(self.reg(DR) as *mut u16, out as u16);
            for _ in 0..100_000 {
                if read_volatile(self.reg(SR)) & SR_RXNE != 0 {
                    return read_volatile(self.reg(DR) as *const u16) as u8;
                }
            }
            0xFF
        }
    }

    /// Wait for the shift register to drain, which must happen before
    /// chip select goes high or the last byte is cut in half.
    pub fn flush(&self) {
        unsafe {
            for _ in 0..100_000 {
                if read_volatile(self.reg(SR)) & SR_BSY == 0 {
                    return;
                }
            }
        }
    }
}

impl SpiBus for Spi {
    /// Clock `max(tx, rx)` bytes, padding the outgoing side with zeros
    /// and dropping incoming bytes once `rx` is full, which is the
    /// contract every device layer in this tree is built on.
    fn transfer(&mut self, tx: &[u8], rx: &mut [u8]) -> Result<(), BusError> {
        let n = tx.len().max(rx.len());
        for i in 0..n {
            let got = Spi::transfer(self, tx.get(i).copied().unwrap_or(0));
            if let Some(slot) = rx.get_mut(i) {
                *slot = got;
            }
        }
        self.flush();
        Ok(())
    }
}
