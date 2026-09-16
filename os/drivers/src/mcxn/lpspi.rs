//! An LP_FLEXCOMM as an LPSPI controller (the `SpiBus` trait, 8-bit
//! frames, full duplex). The block is the Kinetis LPSPI: a transmit
//! command word (`TCR`: mode, frame size, chip select, prescaler), a
//! transmit and a receive FIFO, at the LP_FLEXCOMM base once `PSELID`
//! says 2 (header: `LPSPI1_BASE` equals `LP_FLEXCOMM1`; the bit
//! positions from the same header). Clocked from FRO_HF (48 MHz
//! through the undivided `fro_hf_div`), so the clock divides down to
//! 24 MHz at the top; the transmit FIFO is kept full and the receive
//! FIFO drained behind it. What the wire carries with 8-bit frames
//! (MEASURED, loopback, 2026-09-16): 1.04 Mbit/s at 1 MHz, 5.4 at 6,
//! 9.3 at 12, 12.6 at 24; past 12 MHz the core's per-frame loop is
//! the limit, and 32-bit frames or DMA would be the next step.
//!
//! The board's SPI header is LP_FLEXCOMM 1: P0.24 SOUT (`FC1_P0`),
//! P0.25 SIN (`FC1_P1`), P0.26 SCK (`FC1_P2`), function 2; P0.27
//! would be PCS0 and is the green LED's pad, so chip select is a GPIO
//! of the device layer's choosing, as the trait wants.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{BusError, SpiBus};

use super::{port, syscon};

const PSELID: usize = 0xFF8;
const PSELID_LPSPI: u32 = 2;
const PARAM: usize = 0x04;
const CR: usize = 0x10;
const SR: usize = 0x14;
const CFGR1: usize = 0x24;
const CCR: usize = 0x40;
const FCR: usize = 0x58;
const FSR: usize = 0x5C;
const TCR: usize = 0x60;
const TDR: usize = 0x64;
const RSR: usize = 0x70;
const RDR: usize = 0x74;

const CR_MEN: u32 = 1 << 0;
const CR_RST: u32 = 1 << 1;
const CR_RTF: u32 = 1 << 8;
const CR_RRF: u32 = 1 << 9;
const SR_TEF: u32 = 1 << 11;
const SR_REF: u32 = 1 << 12;
const SR_MBF: u32 = 1 << 24;
const CFGR1_MASTER: u32 = 1 << 0;
const CFGR1_NOSTALL: u32 = 1 << 3;
const RSR_RXEMPTY: u32 = 1 << 1;
const TCR_CPHA: u32 = 1 << 30;
const TCR_CPOL: u32 = 1 << 31;
const PATIENCE: u32 = 2_000_000;

pub struct Spi {
    base: usize,
    tcr: u32,
    /// The FIFOs' depths in frames, from `PARAM`.
    tx_fifo: u32,
    rx_fifo: u32,
}

/// The clock divider for `hz` from `clock`: SCK = clock / (2^prescale *
/// (SCKDIV + 2)). Returns (prescale, sckdiv, the rate that gives).
fn divider(clock: u32, hz: u32) -> Option<(u32, u32, u32)> {
    for prescale in 0..8u32 {
        let clk = clock >> prescale;
        let div = clk / hz.max(1);
        if div < 2 {
            return None;
        }
        if div - 2 <= 255 {
            return Some((prescale, div - 2, clk / div));
        }
    }
    None
}

impl Spi {
    /// LP_FLEXCOMM `index` as an SPI controller in `mode` (0 to 3) at
    /// up to `hz`, on `(port, pin, function)` for SOUT, SIN and SCK.
    /// Returns the bus and the rate it runs at.
    pub fn new(index: usize, mode: u8, hz: u32, sout: (u8, u8, u8), sin: (u8, u8, u8), sck: (u8, u8, u8)) -> Option<(Spi, u32)> {
        let clock = syscon::fro_hf_div_hz();
        let (prescale, sckdiv, actual) = divider(clock, hz)?;
        syscon::enable(syscon::flexcomm(index));
        syscon::flexcomm_clock(index, syscon::FlexcommClock::FroHfDiv);
        port::function(sout.0, sout.1, sout.2);
        port::function_pull(sin.0, sin.1, sin.2, port::Pull::Down);
        port::function(sck.0, sck.1, sck.2);
        let base = super::lpi2c::flexcomm_base(index);
        // SAFETY: the block is clocked above and the caller owns it.
        unsafe { write_volatile((base + PSELID) as *mut u32, PSELID_LPSPI) };
        let mut tcr = 7; // 8-bit frames
        tcr |= prescale << 27;
        if mode & 1 != 0 {
            tcr |= TCR_CPHA;
        }
        if mode & 2 != 0 {
            tcr |= TCR_CPOL;
        }
        let mut spi = Spi { base, tcr, tx_fifo: 4, rx_fifo: 4 };
        let param = spi.rd(PARAM);
        spi.tx_fifo = 1 << (param & 0xFF).min(8);
        spi.rx_fifo = 1 << ((param >> 8) & 0xFF).min(8);
        spi.wr(CR, CR_RST);
        spi.wr(CR, 0);
        spi.wr(CFGR1, CFGR1_MASTER | CFGR1_NOSTALL);
        // No delays around chip select or between frames: chip select
        // is a GPIO in the device layer's hands, and with delays of a
        // clock each an 8-bit frame paid three bit times of gaps
        // (MEASURED: three quarters of the set rate at 1 MHz).
        spi.wr(CCR, sckdiv);
        spi.wr(FCR, 0);
        spi.wr(SR, 0xFFFF_FFFF);
        spi.wr(CR, CR_MEN);
        spi.wr(TCR, tcr);
        Some((spi, actual))
    }

    fn rd(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }
    fn wr(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    pub fn idle(&self) -> bool {
        self.rd(SR) & SR_MBF == 0
    }

    fn reset_fifos(&self) {
        self.wr(CR, CR_MEN | CR_RTF | CR_RRF);
        self.wr(SR, 0xFFFF_FFFF);
    }

    /// Frames waiting in the transmit FIFO.
    fn tx_count(&self) -> u32 {
        self.rd(FSR) & 0x1F
    }

    fn pull(&self) -> Result<u8, BusError> {
        for _ in 0..PATIENCE {
            if self.rd(RSR) & RSR_RXEMPTY == 0 {
                return Ok(self.rd(RDR) as u8);
            }
            if self.rd(SR) & (SR_TEF | SR_REF) != 0 {
                self.reset_fifos();
                return Err(BusError::Bus);
            }
        }
        self.reset_fifos();
        Err(BusError::Timeout)
    }
}

impl SpiBus for Spi {
    fn transfer(&mut self, tx: &[u8], rx: &mut [u8]) -> Result<(), BusError> {
        let n = tx.len().max(rx.len());
        self.wr(SR, SR_TEF | SR_REF);
        self.wr(TCR, self.tcr);
        // Keep the transmit FIFO full and take frames out as they land,
        // never more in flight than the receive FIFO can hold, so
        // nothing is lost while the core is between the two.
        let window = self.tx_fifo.min(self.rx_fifo) as usize;
        let (mut sent, mut got) = (0usize, 0usize);
        while got < n {
            while sent < n && sent - got < window && self.tx_count() < self.tx_fifo {
                self.wr(TDR, *tx.get(sent).unwrap_or(&0) as u32);
                sent += 1;
            }
            let b = self.pull()?;
            if let Some(slot) = rx.get_mut(got) {
                *slot = b;
            }
            got += 1;
        }
        Ok(())
    }
}
