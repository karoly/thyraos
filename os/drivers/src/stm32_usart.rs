//! STM32 (H7-family) USART: polled TX, polled or interrupt-driven RX.
//!
//! Unlike the PL011/16550 QEMU consoles, nothing pre-programs this one, so
//! `init` sets the baud divisor itself. RCC and GPIO alternate-function
//! setup stay with the platform, because they are board wiring rather
//! than UART behavior.

use core::ptr;

const CR1: usize = 0x00;
const BRR: usize = 0x0c;
const ISR: usize = 0x1c;
const ICR: usize = 0x20;
const RDR: usize = 0x24;
const TDR: usize = 0x28;

const CR1_UE: u32 = 1 << 0;
const CR1_RE: u32 = 1 << 2;
const CR1_TE: u32 = 1 << 3;
const CR1_RXFNEIE: u32 = 1 << 5;
const CR1_FIFOEN: u32 = 1 << 29;
const ISR_RXFNE: u32 = 1 << 5;
const ISR_TXFNF: u32 = 1 << 7;
/// PE | FE | NE | ORE sticky error flags, cleared by writing ICR.
const ERR_FLAGS: u32 = 0b1111;

pub struct Stm32Usart {
    base: usize,
}

impl Stm32Usart {
    /// # Safety
    /// `base` must be an STM32 USART register block with its bus clock
    /// enabled, mapped as device memory, not driven concurrently elsewhere.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    /// Construct from a device-tree node (caller still routes pins and
    /// enables the peripheral clock, then calls [`Stm32Usart::init`] with
    /// `node.mmio.clock_hz`).
    ///
    /// # Safety
    /// Same contract as [`Stm32Usart::new`].
    pub const unsafe fn from_node(node: &thyra_hal::dt::UartNode) -> Self {
        Self { base: node.mmio.base }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    /// 8N1 at `kernel_clock_hz / baud`, FIFO enabled.
    pub fn init(&self, kernel_clock_hz: u32, baud: u32) {
        self.init_with_fifo(kernel_clock_hz, baud, true)
    }

    /// As [`Stm32Usart::init`], for the members of this family that
    /// have no FIFO.
    ///
    /// The register map is otherwise identical across the family, which
    /// is why one driver serves an H7 and an L0. CR1 bit 29 is the
    /// exception: FIFOEN on the parts that have a FIFO, reserved on the
    /// ones that do not. Writing a reserved bit is the kind of thing
    /// that works until a later part gives it a meaning, so the caller
    /// says which part it has.
    pub fn init_without_fifo(&self, kernel_clock_hz: u32, baud: u32) {
        self.init_with_fifo(kernel_clock_hz, baud, false)
    }

    fn init_with_fifo(&self, kernel_clock_hz: u32, baud: u32, fifo: bool) {
        let fifo = if fifo { CR1_FIFOEN } else { 0 };
        unsafe {
            ptr::write_volatile(self.reg(BRR), (kernel_clock_hz + baud / 2) / baud);
            // FIFOEN may only change while UE is clear, hence two writes.
            ptr::write_volatile(self.reg(CR1), fifo | CR1_TE | CR1_RE);
            ptr::write_volatile(self.reg(CR1), fifo | CR1_TE | CR1_RE | CR1_UE);
        }
    }

    pub fn write_byte(&self, b: u8) {
        unsafe {
            // Bounded (the imx7 policy): a wedged FIFO drops the byte
            // rather than hanging the system behind the console.
            for _ in 0..1_000_000 {
                if ptr::read_volatile(self.reg(ISR)) & ISR_TXFNF != 0 {
                    ptr::write_volatile(self.reg(TDR), b as u32);
                    return;
                }
            }
        }
    }

    /// Non-blocking read: one byte from the RX FIFO if available.
    pub fn read_byte(&self) -> Option<u8> {
        unsafe {
            if ptr::read_volatile(self.reg(ISR)) & ISR_RXFNE != 0 {
                Some(ptr::read_volatile(self.reg(RDR)) as u8)
            } else {
                None
            }
        }
    }

    /// Interrupt on RX-FIFO-not-empty (wire the USART's NVIC line too).
    pub fn enable_rx_interrupt(&self) {
        unsafe {
            let cr1 = ptr::read_volatile(self.reg(CR1));
            ptr::write_volatile(self.reg(CR1), cr1 | CR1_RXFNEIE);
        }
    }

    /// Clear sticky error flags (call from the RX ISR so an overrun can't
    /// wedge the interrupt).
    pub fn clear_errors(&self) {
        unsafe {
            if ptr::read_volatile(self.reg(ISR)) & ERR_FLAGS != 0 {
                ptr::write_volatile(self.reg(ICR), ERR_FLAGS);
            }
        }
    }
}
