//! i.MX UART (the NXP IP, not a 16550).
//!
//! The bootloader has already configured baud and pin muxing for the
//! console, so this driver only moves bytes.
//!
//! Transmit readiness comes from UTS.TXFULL, *not* USR1.TRDY. TRDY only
//! asserts once the TxFIFO drops below the trigger level in UFCR.TXTL,
//! and U-Boot leaves TXTL at 0 — a level the FIFO can never fall below —
//! so TRDY reads 0 forever on an idle port and polling it wedges the
//! console. U-Boot and Linux both avoid TRDY for exactly this reason.
//! TXFULL is a direct property of the FIFO and owes nothing to how the
//! bootloader configured it.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{SerialRx, SerialTx};

const URXD: usize = 0x00;
const UTXD: usize = 0x40;
const USR2: usize = 0x98;
const UTS: usize = 0xb4;

const UTS_TXFULL: u32 = 1 << 4; // no room in the transmit FIFO
const USR2_RDR: u32 = 1 << 0; // receive data ready

/// Bound on the TxFIFO drain wait. The console must never be able to
/// hang the whole system on a status bit: at 115200 baud a full 32-byte
/// FIFO drains in ~3 ms, so this is many orders of magnitude of slack —
/// it trips only when the hardware is genuinely not draining, and then
/// drops the byte rather than spinning forever.
const TX_SPIN_LIMIT: u32 = 1_000_000;

pub struct ImxUart {
    base: usize,
}

impl ImxUart {
    /// # Safety
    /// `base` must be an i.MX UART register block, clocked and muxed
    /// (true for the console the bootloader was using).
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }
}

impl SerialTx for ImxUart {
    fn write_byte(&mut self, b: u8) {
        unsafe {
            let mut spins = 0;
            while read_volatile(self.reg(UTS)) & UTS_TXFULL != 0 {
                spins += 1;
                if spins >= TX_SPIN_LIMIT {
                    return; // drop the byte; never wedge the caller
                }
            }
            write_volatile(self.reg(UTXD), b as u32);
        }
    }
}

impl SerialRx for ImxUart {
    fn read_byte(&mut self) -> Option<u8> {
        unsafe {
            if read_volatile(self.reg(USR2)) & USR2_RDR != 0 {
                Some(read_volatile(self.reg(URXD)) as u8)
            } else {
                None
            }
        }
    }
}
