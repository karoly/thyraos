//! The LiteX UART (`litex.soc.cores.uart.UART`), as found in any LiteX
//! SoC that puts its console on a plain serial PHY.
//!
//! Every register is one CSR word (32-bit CSR data width, the LiteX
//! default):
//!
//! | register | offset | meaning |
//! | --- | --- | --- |
//! | `rxtx` | `0x00` | write: queue a byte; read: the byte at the head of the receive FIFO |
//! | `txfull` | `0x04` | 1 while the transmit FIFO is full |
//! | `rxempty` | `0x08` | 1 while the receive FIFO is empty |
//! | `ev_status` | `0x0c` | the event sources' current levels |
//! | `ev_pending` | `0x10` | bit 0 tx, bit 1 rx; write 1 to clear |
//! | `ev_enable` | `0x14` | which pending events raise the interrupt line |
//! | `txempty` | `0x18` | 1 once the transmit FIFO has drained |
//! | `rxfull` | `0x1c` | 1 while the receive FIFO is full |
//!
//! **Reading `rxtx` does not consume the byte.** The receive FIFO pops
//! when the rx event is cleared, by writing bit 1 of `ev_pending`; a
//! driver that only reads `rxtx` sees the same byte forever. Both events
//! are level sources (rx: the FIFO holds a byte; tx: the FIFO has room),
//! so the tx event is useless as an interrupt and is left disabled.
//!
//! The baud rate is fixed in the gateware (the PHY's tuning word is
//! computed from the system clock at build time), so there is nothing
//! to configure here.

use core::ptr::{read_volatile, write_volatile};

const RXTX: usize = 0x00;
const TXFULL: usize = 0x04;
const RXEMPTY: usize = 0x08;
const EV_PENDING: usize = 0x10;
const EV_ENABLE: usize = 0x14;

const EV_RX: u32 = 1 << 1;

pub struct LitexUart {
    base: usize,
}

impl LitexUart {
    /// # Safety
    /// `base` must be the UART's CSR block, mapped as device memory and
    /// not driven concurrently elsewhere.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    #[inline]
    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    /// Blocking write of one byte.
    pub fn write_byte(&self, b: u8) {
        unsafe {
            // Bounded (the imx7 policy): drop rather than wedge.
            let mut spins = 0u32;
            while read_volatile(self.reg(TXFULL)) != 0 {
                spins += 1;
                if spins > 1_000_000 {
                    return;
                }
            }
            write_volatile(self.reg(RXTX), b as u32);
        }
    }

    /// Non-blocking read: one byte if the receive FIFO has any, popped.
    pub fn read_byte(&self) -> Option<u8> {
        unsafe {
            if read_volatile(self.reg(RXEMPTY)) != 0 {
                return None;
            }
            let b = read_volatile(self.reg(RXTX)) as u8;
            write_volatile(self.reg(EV_PENDING), EV_RX); // pops the FIFO
            Some(b)
        }
    }

    /// Raise the interrupt line while a byte is waiting. Draining the
    /// FIFO with [`read_byte`](Self::read_byte) is the whole
    /// acknowledgement: the rx event is a level.
    pub fn enable_rx_interrupt(&self) {
        unsafe {
            let en = read_volatile(self.reg(EV_ENABLE));
            write_volatile(self.reg(EV_ENABLE), en | EV_RX);
        }
    }
}
