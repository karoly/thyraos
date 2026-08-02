//! USIC channel in ASC (UART) mode, 8N1, polled.
//!
//! The USIC is a universal serial engine; this driver does the minimal
//! ASC bring-up: kernel enable, fractional divider, 16× oversampling,
//! frame/word length 8, transmit via TBUF (TDV poll), receive via RBUF
//! (PSR receive-indication flags). Register offsets per the XMC4700 RM;
//! DX0 input source letter is board wiring (VERIFY at bring-up).

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{SerialRx, SerialTx};

// Offsets from the XMC4700 CMSIS header (USIC_CH_TypeDef). Verified on
// silicon — an earlier set was uniformly 8 bytes high, which quietly
// wrote each field into its neighbour (SCTR landed in PCR, TCSR in CCR),
// so the channel never left disabled mode.
const KSCFG: usize = 0x00C;
const FDR: usize = 0x010;
const BRG: usize = 0x014;
const INPR: usize = 0x018;
const DX0CR: usize = 0x01C;
const TBCTR: usize = 0x064;
const RBCTR: usize = 0x068;
const OUTR: usize = 0x09C;
const TRBSR: usize = 0x060;
const SCTR: usize = 0x034;
const TCSR: usize = 0x038;
const PCR: usize = 0x03C;
const CCR: usize = 0x040;
const PSR: usize = 0x048;
const PSCR: usize = 0x04C;
const RBUF: usize = 0x054;
const TBUF0: usize = 0x080;

const KSCFG_MODEN_BPMODEN: u32 = 0b11;
const CCR_MODE_ASC: u32 = 0x2;
const TCSR_TDV: u32 = 1 << 7;
/// PSR ASC-mode receive indications: RIF (bit 14) and AIF (bit 15).
/// NOT bit 13 — that is TBIF, a *transmit* flag, and treating it as
/// receive data makes every character the console prints look like an
/// incoming keystroke (an endless prompt storm on hardware).
const PSR_RX_FLAGS: u32 = (1 << 14) | (1 << 15);

pub struct UsicUart {
    base: usize,
}

impl UsicUart {
    /// # Safety
    /// `base` must be a USIC channel register block with module clock
    /// enabled and reset released (see `scu::enable`).
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    /// 8N1 at `baud` from the peripheral clock; `dx0_source` selects the
    /// RX input mux (DX0A=0, DX0B=1, ... — board wiring).
    pub fn init(&self, clock_hz: u32, baud: u32, dx0_source: u8) {
        unsafe {
            write_volatile(self.reg(KSCFG), KSCFG_MODEN_BPMODEN);
            let _ = read_volatile(self.reg(KSCFG));

            // Fractional divider: f_FD = clock * STEP / 1024.
            // Target f_FD = 16 * baud (PDIV = 0).
            let step = ((16u64 * baud as u64 * 1024) / clock_hz as u64) as u32;
            write_volatile(self.reg(FDR), (0b10 << 14) | (step & 0x3FF));
            // 16 time quanta per bit (DCTQ = 15), PDIV = 0.
            write_volatile(self.reg(BRG), 15 << 10);

            // SCTR: SDIR=0 (LSB first — ASC), PDL=1 (line idles HIGH:
            // with PDL=0 the receiver sees a permanent break and decodes
            // 0x00 forever), TRM=1, FLE=7 and WLE=7 (8-bit frames/words).
            write_volatile(
                self.reg(SCTR),
                (1 << 1) | (1 << 8) | (7 << 16) | (7 << 24),
            );
            // TCSR: TDEN=1 (TBUF valid triggers a transfer), TDSSM=1
            // (single-shot: TBUF is cleared after each frame).
            write_volatile(self.reg(TCSR), (1 << 10) | (1 << 8));
            // ASC: 3-sample majority, sample point mid-bit (9 of 16).
            write_volatile(self.reg(PCR), 1 | (9 << 8));
            // RX input select.
            write_volatile(self.reg(DX0CR), dx0_source as u32 & 0x7);
            // Go: ASC mode starts the kernel.
            write_volatile(self.reg(CCR), CCR_MODE_ASC);
        }
    }

    /// Enable a 16-entry receive FIFO (buffer entries 0..15). Without it
    /// the channel holds a single byte, and anything typed while the
    /// console prints (interrupts masked) is lost.
    pub fn enable_rx_fifo(&self) {
        unsafe {
            // RBCTR: SIZE=4 (16 entries), DPTR=0, LIMIT=0 (event per byte),
            // LOF=1 (event when filling level exceeds LIMIT), SRBTEN.
            write_volatile(
                self.reg(RBCTR),
                (4 << 24) | (0 << 0) | (0 << 8) | (1 << 28) | (1 << 30),
            );
            // Transmit stays unbuffered: SIZE=0 disables the TX FIFO.
            write_volatile(self.reg(TBCTR), 0);
        }
    }

    /// Route receive events to service-request line 0 and enable them, so
    /// a byte wakes an interrupt instead of waiting for the next poll
    /// (the USIC's receive buffer is 1-2 bytes deep — polling at tick rate
    /// drops nearly every character of a typed line). The platform binds
    /// the matching NVIC line (USIC0 SR0 = IRQ 84 on the XMC4700).
    pub fn enable_rx_interrupt(&self) {
        unsafe {
            // RINP/AINP = 0 → both receive events raise SR0.
            let inpr = read_volatile(self.reg(INPR)) & !((0x7 << 8) | (0x7 << 12));
            write_volatile(self.reg(INPR), inpr);
            let ccr = read_volatile(self.reg(CCR));
            write_volatile(self.reg(CCR), ccr | (1 << 14) | (1 << 15)); // RIEN|AIEN
        }
    }
}

impl SerialTx for UsicUart {
    fn write_byte(&mut self, b: u8) {
        unsafe {
            while read_volatile(self.reg(TCSR)) & TCSR_TDV != 0 {}
            write_volatile(self.reg(TBUF0), b as u32);
        }
    }
}

impl SerialRx for UsicUart {
    fn read_byte(&mut self) -> Option<u8> {
        unsafe {
            // With the FIFO enabled, RNEMPTY (TRBSR bit 3) is the truth and
            // data comes from OUTR; without it, fall back to the PSR flags
            // and RBUF.
            if read_volatile(self.reg(RBCTR)) >> 24 & 0x7 != 0 {
                if read_volatile(self.reg(TRBSR)) & (1 << 3) != 0 {
                    write_volatile(self.reg(PSCR), PSR_RX_FLAGS);
                    return Some(read_volatile(self.reg(OUTR)) as u8);
                }
                return None;
            }
            if read_volatile(self.reg(PSR)) & PSR_RX_FLAGS != 0 {
                write_volatile(self.reg(PSCR), PSR_RX_FLAGS);
                Some(read_volatile(self.reg(RBUF)) as u8)
            } else {
                None
            }
        }
    }
}
