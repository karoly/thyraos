//! SPI master (the H7's FIFO-based SPI IP), mode 0, 8-bit frames, polling.
//!
//! The caller routes SCK/MISO/MOSI pins (AF) and enables the peripheral
//! clock; chip-select is a plain GPIO `OutputPin` owned by the caller —
//! software CS composes better than the IP's hardware SS for multi-device
//! buses.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::dt::MmioNode;
use thyra_hal::{BusError, SpiBus};

const CR1: usize = 0x00;
const CFG1: usize = 0x08;
const CFG2: usize = 0x0C;
const SR: usize = 0x14;
const TXDR: usize = 0x20;
const RXDR: usize = 0x30;

const CR1_SPE: u32 = 1;
const CR1_CSTART: u32 = 1 << 9;
const CFG2_MASTER: u32 = 1 << 22;
const CFG2_SSM: u32 = 1 << 26;
const CFG2_SSIOP_HIGH: u32 = 1 << 28; // SSI level with SSM
const SR_RXP: u32 = 1 << 0;
const SR_TXP: u32 = 1 << 1;

pub struct Spi {
    base: usize,
}

impl Spi {
    /// `mbr` = baud divisor exponent: sck = kernel_clk / 2^(mbr+1).
    pub fn new(node: &MmioNode, mbr: u8) -> Spi {
        let base = node.base;
        unsafe {
            write_volatile((base + CR1) as *mut u32, 0);
            // 8-bit frames (DSIZE=7), FIFO threshold 1, baud divider.
            write_volatile((base + CFG1) as *mut u32, 7 | ((mbr as u32 & 0x7) << 28));
            write_volatile(
                (base + CFG2) as *mut u32,
                CFG2_MASTER | CFG2_SSM | CFG2_SSIOP_HIGH,
            );
            write_volatile((base + CR1) as *mut u32, CR1_SPE);
        }
        Spi { base }
    }

    fn wait(&self, flag: u32) -> Result<(), BusError> {
        for _ in 0..1_000_000 {
            if unsafe { read_volatile((self.base + SR) as *const u32) } & flag != 0 {
                return Ok(());
            }
        }
        Err(BusError::Timeout)
    }
}

impl SpiBus for Spi {
    fn transfer(&mut self, tx: &[u8], rx: &mut [u8]) -> Result<(), BusError> {
        let n = tx.len().max(rx.len());
        unsafe {
            // TSIZE then (re)start the transfer.
            write_volatile((self.base + 0x04) as *mut u32, n as u32); // CR2.TSIZE
            write_volatile(
                (self.base + CR1) as *mut u32,
                CR1_SPE | CR1_CSTART,
            );
            for i in 0..n {
                self.wait(SR_TXP)?;
                let b = *tx.get(i).unwrap_or(&0);
                write_volatile((self.base + TXDR) as *mut u8, b);
                self.wait(SR_RXP)?;
                let r = read_volatile((self.base + RXDR) as *const u8);
                if let Some(slot) = rx.get_mut(i) {
                    *slot = r;
                }
            }
        }
        Ok(())
    }
}
