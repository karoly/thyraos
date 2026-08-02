//! USIC channel in ASC (UART) mode, 8N1, polled.
//!
//! The USIC is a universal serial engine; this driver does the minimal
//! ASC bring-up: kernel enable, fractional divider, 16× oversampling,
//! frame/word length 8, transmit via TBUF (TDV poll), receive via RBUF
//! (PSR receive-indication flags). Register offsets per the XMC4700 RM;
//! DX0 input source letter is board wiring (VERIFY at bring-up).

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{SerialRx, SerialTx};

const KSCFG: usize = 0x00C;
const FDR: usize = 0x018;
const BRG: usize = 0x01C;
const DX0CR: usize = 0x024;
const SCTR: usize = 0x03C;
const TCSR: usize = 0x040;
const PCR: usize = 0x044;
const CCR: usize = 0x048;
const PSR: usize = 0x050;
const PSCR: usize = 0x054;
const RBUF: usize = 0x05C;
const TBUF0: usize = 0x080;

const KSCFG_MODEN_BPMODEN: u32 = 0b11;
const CCR_MODE_ASC: u32 = 0x2;
const TCSR_TDV: u32 = 1 << 24;
/// PSR receive indication + alternative receive (parity-error frames).
const PSR_RX_FLAGS: u32 = (1 << 14) | (1 << 13);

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

            // 8-bit frames, MSB-shift config for ASC, passive high.
            write_volatile(self.reg(SCTR), 1 | (1 << 8) | (7 << 16) | (7 << 24));
            // Transmit: TDV single-shot mode.
            write_volatile(self.reg(TCSR), (1 << 10) | (1 << 8));
            // ASC: 3-sample majority, sample point mid-bit (9 of 16).
            write_volatile(self.reg(PCR), 1 | (9 << 8));
            // RX input select.
            write_volatile(self.reg(DX0CR), dx0_source as u32 & 0x7);
            // Go: ASC mode starts the kernel.
            write_volatile(self.reg(CCR), CCR_MODE_ASC);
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
            if read_volatile(self.reg(PSR)) & PSR_RX_FLAGS != 0 {
                write_volatile(self.reg(PSCR), PSR_RX_FLAGS);
                Some(read_volatile(self.reg(RBUF)) as u8)
            } else {
                None
            }
        }
    }
}
