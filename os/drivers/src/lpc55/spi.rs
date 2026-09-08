//! A Flexcomm as an SPI master (UM11126 chapter 34), including the
//! high-speed one, Flexcomm 8.
//!
//! The FIFO carries control bits with every word written to `FIFOWR`:
//! which slave selects are asserted (`TXSSELn_N`, active low), whether
//! the selects deassert after this word (`EOT`), whether the received
//! word is to be kept or dropped (`RXIGNORE`), and the word length
//! minus one (`LEN`) (34.7.5). Chip select is therefore the block's,
//! per word, and a transaction is a run of words with `EOT` on the
//! last. The device layers in this tree frame their transactions with
//! a GPIO chip select of their own instead, so this driver leaves the
//! hardware selects deasserted and drives every word with no select
//! at all; the GPIO does the framing, as it does on the other boards.
//! The bus clock is the Flexcomm clock over `DIV + 1` (34.7.4.1), at
//! most 33 MHz for an ordinary Flexcomm and 50 MHz for the high-speed
//! one (34.3). Transmit stalls once the receive FIFO fills, so every
//! word is either read back or marked `RXIGNORE` (34.7.8).

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{BusError, SpiBus};

use super::syscon;

const CFG: usize = 0x400;
const STAT: usize = 0x408;
const DIV: usize = 0x424;
const FIFOCFG: usize = 0xE00;
const FIFOSTAT: usize = 0xE04;
const FIFOWR: usize = 0xE20;
const FIFORD: usize = 0xE30;
const PSELID: usize = 0xFF8;

const CFG_ENABLE: u32 = 1 << 0;
const CFG_MASTER: u32 = 1 << 2;
const CFG_CPHA: u32 = 1 << 4;
const CFG_CPOL: u32 = 1 << 5;
const STAT_MSTIDLE: u32 = 1 << 8;
const FIFOCFG_ENABLETX: u32 = 1 << 0;
const FIFOCFG_ENABLERX: u32 = 1 << 1;
const FIFOCFG_EMPTYTX: u32 = 1 << 16;
const FIFOCFG_EMPTYRX: u32 = 1 << 17;
const FIFOSTAT_TXNOTFULL: u32 = 1 << 5;
const FIFOSTAT_RXNOTEMPTY: u32 = 1 << 6;
/// All four selects deasserted: the GPIO frames the transaction.
const FIFOWR_NO_SSEL: u32 = 0xF << 16;
const FIFOWR_RXIGNORE: u32 = 1 << 22;
const FIFOWR_LEN8: u32 = 7 << 24;
const PSELID_SPI: u32 = 2;

/// The high-speed SPI, Flexcomm 8 (UM11126 2.1).
pub const HS_SPI: usize = 8;

pub struct Spi {
    base: usize,
}

impl Spi {
    /// Take Flexcomm `index` as an SPI master in mode `mode` (0 to 3)
    /// at up to `hz`, from the 96 MHz FRO. Returns the driver and the
    /// clock it actually got, which is 96 MHz over an integer.
    pub fn new(index: usize, mode: u8, hz: u32) -> (Spi, u32) {
        let (base, gate) = if index == HS_SPI {
            (0x4009_F000, syscon::HS_LSPI)
        } else {
            (syscon::flexcomm_base(index), syscon::flexcomm(index))
        };
        syscon::enable(gate);
        const SRC: u32 = 96_000_000;
        if index == HS_SPI {
            syscon::hs_spi_clock(syscon::FlexcommClock::Fro96M);
        } else {
            syscon::flexcomm_clock(index, syscon::FlexcommClock::Fro96M);
        }
        let div = (SRC / hz.max(1)).clamp(1, 0x10000);
        let spi = Spi { base };
        spi.set(PSELID, PSELID_SPI);
        spi.set(DIV, div - 1);
        spi.set(FIFOCFG, FIFOCFG_ENABLETX | FIFOCFG_ENABLERX | FIFOCFG_EMPTYTX | FIFOCFG_EMPTYRX);
        let mut cfg = CFG_MASTER;
        if mode & 1 != 0 {
            cfg |= CFG_CPHA;
        }
        if mode & 2 != 0 {
            cfg |= CFG_CPOL;
        }
        spi.set(CFG, cfg);
        spi.set(CFG, cfg | CFG_ENABLE);
        (spi, SRC / div)
    }

    fn reg(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn set(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    fn wait(&self, bit: u32) -> bool {
        for _ in 0..1_000_000u32 {
            if self.reg(FIFOSTAT) & bit != 0 {
                return true;
            }
        }
        false
    }

    /// Whether the transmitter has gone quiet, from `STAT.MSTIDLE`.
    pub fn idle(&self) -> bool {
        self.reg(STAT) & STAT_MSTIDLE != 0
    }
}

impl SpiBus for Spi {
    fn transfer(&mut self, tx: &[u8], rx: &mut [u8]) -> Result<(), BusError> {
        let n = tx.len().max(rx.len());
        for i in 0..n {
            let out = tx.get(i).copied().unwrap_or(0) as u32;
            let keep = i < rx.len();
            if !self.wait(FIFOSTAT_TXNOTFULL) {
                return Err(BusError::Timeout);
            }
            self.set(
                FIFOWR,
                out | FIFOWR_NO_SSEL | FIFOWR_LEN8 | if keep { 0 } else { FIFOWR_RXIGNORE },
            );
            if keep {
                if !self.wait(FIFOSTAT_RXNOTEMPTY) {
                    return Err(BusError::Timeout);
                }
                rx[i] = self.reg(FIFORD) as u8;
            }
        }
        Ok(())
    }
}
