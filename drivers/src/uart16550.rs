//! 16550-compatible UART.
//!
//! Used by QEMU virt riscv64 (ns16550a at 0x1000_0000, byte registers,
//! `reg_shift = 0`) and later by the RTD1619B, whose UARTs are the same
//! family but with 32-bit-spaced registers (`reg_shift = 2`). The previous
//! boot stage (OpenSBI / U-Boot) has already programmed the divisor, so we
//! only poll LSR and feed THR.

use core::ptr;

const THR: usize = 0; // transmit holding register (write)
const RBR: usize = 0; // receive buffer register (read)
const IER: usize = 1; // interrupt enable register
const IER_RDA: u8 = 1 << 0; // received-data-available interrupt
const LSR: usize = 5; // line status register
const LSR_DR: u8 = 1 << 0; // receive data ready
const LSR_THRE: u8 = 1 << 5; // transmit holding register empty

pub struct Uart16550 {
    base: usize,
    reg_shift: usize,
}

impl Uart16550 {
    /// # Safety
    /// `base` must point at a 16550 register block, mapped as device
    /// memory, not driven concurrently elsewhere. `reg_shift` is the
    /// log2 spacing between registers (0 = packed bytes, 2 = one per u32).
    pub const unsafe fn new(base: usize, reg_shift: usize) -> Self {
        Self { base, reg_shift }
    }

    fn reg(&self, index: usize) -> *mut u8 {
        (self.base + (index << self.reg_shift)) as *mut u8
    }

    pub fn write_byte(&self, b: u8) {
        unsafe {
            // Bounded (the imx7 policy): a wedged FIFO drops the byte
            // rather than hanging the system behind the console.
            for _ in 0..1_000_000 {
                if ptr::read_volatile(self.reg(LSR)) & LSR_THRE != 0 {
                    ptr::write_volatile(self.reg(THR), b);
                    return;
                }
            }
        }
    }

    /// Clear a Synopsys DW APB "busy detect" interrupt, if one is up.
    ///
    /// The DW variant of this UART invents an interrupt the original
    /// 16550 has no concept of: writing the line-control register
    /// while the transmitter is busy latches a condition that reports
    /// `0x7` in the interrupt identification register and is cleared
    /// ONLY by reading a Synopsys-specific status register at index
    /// `0x1F`. Nothing else clears it, including draining the receive
    /// FIFO.
    ///
    /// Call it from the interrupt handler, before the drain. If it is
    /// missed, the interrupt re-asserts the instant the handler
    /// returns; on a controller that latches its sources, such as
    /// T-Head's PLIC, the handler then never stops running and the
    /// system livelocks with its console apparently dead.
    ///
    /// Only call it on boards carrying the Synopsys variant
    /// (`snps,dw-apb-uart`); index `0x1F` is not a 16550 register and
    /// reading it elsewhere is not defined.
    pub fn clear_busy_detect(&self) {
        const IIR: usize = 2;
        const USR: usize = 0x1f;
        const IIR_BUSY: u8 = 0x07;
        unsafe {
            if ptr::read_volatile(self.reg(IIR)) & 0x0f == IIR_BUSY {
                let _ = ptr::read_volatile(self.reg(USR));
            }
        }
    }

    /// Ask the UART to raise an interrupt when a byte arrives.
    ///
    /// The controller upstream (a PLIC, say) still has to route the
    /// line, and the previous boot stage has usually left every
    /// interrupt source disabled here, so this is the half nobody
    /// remembers until the console silently never wakes.
    pub fn enable_rx_interrupt(&self) {
        unsafe {
            let ier = self.reg(IER);
            ptr::write_volatile(ier, ptr::read_volatile(ier) | IER_RDA);
        }
    }

    /// Non-blocking read: one byte if available.
    pub fn read_byte(&self) -> Option<u8> {
        unsafe {
            if ptr::read_volatile(self.reg(LSR)) & LSR_DR != 0 {
                Some(ptr::read_volatile(self.reg(RBR) as *const u8))
            } else {
                None
            }
        }
    }
}
