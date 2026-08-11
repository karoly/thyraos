//! USIC channel in SSC (SPI) master mode, polled full duplex.
//!
//! The same shape-shifting serial engine the console UART uses, in its
//! third personality. Register recipe per Infineon's xmc_spi.c
//! (`XMC_SPI_CH_InitEx`): unlimited frame length, 8-bit words, MSB
//! first, and the shift clock idling HIGH with no delay (SPI mode 3,
//! what their own flash example runs against this board's N25Q).
//! Chip select is NOT handled here: the SELOx machinery stays idle and
//! the board glue drives CS as a plain GPIO around each transaction,
//! which keeps multi-part transfers (command, address, data) trivially
//! one frame from the flash's point of view.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{BusError, SpiBus};

// Offsets per the XMC4700 CMSIS header (USIC_CH_TypeDef), the set the
// UART driver verified on silicon.
const KSCFG: usize = 0x00C;
const FDR: usize = 0x010;
const BRG: usize = 0x014;
const DX0CR: usize = 0x01C;
const SCTR: usize = 0x034;
const TCSR: usize = 0x038;
const PCR: usize = 0x03C;
const CCR: usize = 0x040;
const PSR: usize = 0x048;
const PSCR: usize = 0x04C;
const RBUF: usize = 0x054;
const TBCTR: usize = 0x064;
const RBCTR: usize = 0x068;
const TBUF0: usize = 0x080;

const KSCFG_MODEN_BPMODEN: u32 = 0b11;
const CCR_MODE_SSC: u32 = 0x1;
const TCSR_TDV: u32 = 1 << 7;
/// SSC-mode receive indications, same positions as ASC: RIF / AIF.
const PSR_RX_FLAGS: u32 = (1 << 14) | (1 << 15);

pub struct UsicSpi {
    base: usize,
}

impl UsicSpi {
    /// # Safety
    /// `base` must be a USIC channel register block with module clock
    /// enabled and reset released (see `scu::enable_set1`).
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    /// SSC master at roughly `sclk_hz` from `clock_hz`; `dx0_source`
    /// selects the MISO input mux (DX0A=0 ... DX0E=4: board wiring).
    pub fn init(&self, clock_hz: u32, sclk_hz: u32, dx0_source: u8) {
        unsafe {
            write_volatile(self.reg(KSCFG), KSCFG_MODEN_BPMODEN);
            let _ = read_volatile(self.reg(KSCFG));

            // Fractional divider: f_FD = clock * STEP / 1024; the SSC
            // shift clock spends 2 time quanta per bit (DCTQ = 1), so
            // target f_FD = 2 * sclk.
            let step = ((2u64 * sclk_hz as u64 * 1024) / clock_hz as u64).min(1023) as u32;
            write_volatile(self.reg(FDR), (0b10 << 14) | step);
            // DCTQ = 1 (two quanta per bit); SCLKCFG = 01: passive
            // level 1, no delay (mode 3); SCLKOSEL = 0: our own clock.
            write_volatile(self.reg(BRG), (1 << 10) | (1 << 30));

            // SDIR=1 (MSB first, SPI's order), PDL=1, TRM=1, FLE=0x3F
            // (unlimited frame: CS defines the frame, not the USIC),
            // WLE=7 (8-bit words).
            write_volatile(
                self.reg(SCTR),
                1 | (1 << 1) | (1 << 8) | (0x3F << 16) | (7 << 24),
            );
            // TDEN=1, TDSSM=1. NOT the vendor's HPCMD: that bit makes
            // every TBUF write reprogram the shift mode and pin
            // direction from the TBUF register INDEX (their dual/quad
            // switch); plain SPI wants the index meaningless.
            write_volatile(self.reg(TCSR), (1 << 10) | (1 << 8));
            // MSLSEN is NOT optional (found on silicon, then in the
            // RM's master checklist): the internal MSLS frame signal
            // feeds the data shift unit, and without it TDV never
            // drains: the engine idles forever. Select output PINS
            // are a separate matter ("if needed"): none are routed,
            // CS belongs to the glue's GPIO. SELCTR direct mode with
            // line 0 nominally selected, FEM so the frame spans TBUF
            // gaps instead of ending at the first empty moment.
            write_volatile(self.reg(PCR), 1 | (1 << 1) | (1 << 3) | (1 << 16));
            // MISO input select; INSW = 1 (the SSC data path takes
            // the pin through the input switch, unlike the UART).
            write_volatile(self.reg(DX0CR), (dx0_source as u32 & 0x7) | (1 << 4));
            // No FIFOs: this driver is strictly one byte in flight.
            write_volatile(self.reg(TBCTR), 0);
            write_volatile(self.reg(RBCTR), 0);
            write_volatile(self.reg(PSCR), 0xFFFF_FFFF);
            write_volatile(self.reg(CCR), CCR_MODE_SSC);
        }
    }

    /// Clock one byte out while clocking one in (SPI is always full
    /// duplex; a flash ignores MOSI while it answers).
    fn xfer_byte(&mut self, tx: u8) -> Result<u8, BusError> {
        unsafe {
            let mut ok = false;
            for _ in 0..100_000 {
                if read_volatile(self.reg(TCSR)) & TCSR_TDV == 0 {
                    ok = true;
                    break;
                }
            }
            if !ok {
                return Err(BusError::Timeout);
            }
            write_volatile(self.reg(PSCR), PSR_RX_FLAGS);
            write_volatile(self.reg(TBUF0), tx as u32);
            for _ in 0..100_000 {
                if read_volatile(self.reg(PSR)) & PSR_RX_FLAGS != 0 {
                    return Ok(read_volatile(self.reg(RBUF)) as u8);
                }
            }
            Err(BusError::Timeout)
        }
    }
}

impl SpiBus for UsicSpi {
    /// Shift `max(tx.len, rx.len)` bytes: `tx` padded with zeros once
    /// exhausted, incoming bytes stored while `rx` has room.
    fn transfer(&mut self, tx: &[u8], rx: &mut [u8]) -> Result<(), BusError> {
        let n = tx.len().max(rx.len());
        for i in 0..n {
            let out = tx.get(i).copied().unwrap_or(0);
            let got = self.xfer_byte(out)?;
            if let Some(slot) = rx.get_mut(i) {
                *slot = got;
            }
        }
        Ok(())
    }
}
