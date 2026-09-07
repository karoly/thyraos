//! ARM GICv2 interrupt controller (distributor + CPU interface).
//!
//! Enough for M2: enable the controller, unmask individual INTIDs, and
//! ack/EOI from the IRQ handler. QEMU virt uses GICv2 by default; a GICv3
//! sibling driver joins this when a target needs it.

use core::ptr;

// Distributor registers.
const GICD_CTLR: usize = 0x000;
const GICD_ISENABLER: usize = 0x100;
const GICD_ICENABLER: usize = 0x180;
/// One byte per INTID: a bitmask of the CPU interfaces it goes to.
const GICD_ITARGETSR: usize = 0x800;

// CPU interface registers.
const GICC_CTLR: usize = 0x000;
const GICC_PMR: usize = 0x004;
const GICC_IAR: usize = 0x00c;
const GICC_EOIR: usize = 0x010;

/// INTIDs at or above this are special (1023 = spurious); never EOI them.
pub const SPURIOUS: u32 = 1020;

pub struct GicV2 {
    gicd: usize,
    gicc: usize,
}

impl GicV2 {
    /// # Safety
    /// `gicd`/`gicc` must be the distributor and CPU-interface register
    /// blocks of a GICv2, mapped as device memory.
    pub const unsafe fn new(gicd: usize, gicc: usize) -> Self {
        Self { gicd, gicc }
    }

    fn dreg(&self, off: usize) -> *mut u32 {
        (self.gicd + off) as *mut u32
    }

    fn creg(&self, off: usize) -> *mut u32 {
        (self.gicc + off) as *mut u32
    }

    /// Enable distributor and this core's CPU interface, all priorities open.
    pub fn init(&self) {
        unsafe {
            ptr::write_volatile(self.dreg(GICD_CTLR), 1);
            ptr::write_volatile(self.creg(GICC_PMR), 0xff);
            ptr::write_volatile(self.creg(GICC_CTLR), 1);
        }
    }

    /// Mask an interrupt line (used to stop an unowned source storming).
    pub fn disable(&self, intid: u32) {
        let (reg, bit) = (intid as usize / 32, intid % 32);
        unsafe {
            ptr::write_volatile(self.dreg(GICD_ICENABLER + reg * 4), 1 << bit);
        }
    }

    /// Route a shared interrupt to a set of CPU interfaces.
    ///
    /// Shared interrupts come out of reset targeting **no core**, so
    /// enabling one is not enough to receive it: it stays pending in
    /// the distributor and is never delivered anywhere, which looks
    /// exactly like a peripheral that is not raising it. Private
    /// interrupts (below 32) are banked per core and have no targets
    /// register, so they are left alone.
    pub fn set_target(&self, intid: u32, cpu_mask: u8) {
        if intid >= 32 {
            unsafe {
                ptr::write_volatile(
                    (self.gicd + GICD_ITARGETSR + intid as usize) as *mut u8,
                    cpu_mask,
                );
            }
        }
    }

    pub fn enable(&self, intid: u32) {
        let (reg, bit) = (intid as usize / 32, intid % 32);
        unsafe {
            ptr::write_volatile(self.dreg(GICD_ISENABLER + reg * 4), 1 << bit);
        }
    }

    /// Acknowledge the pending interrupt; returns the raw IAR value
    /// (INTID in the low 10 bits).
    pub fn ack(&self) -> u32 {
        unsafe { ptr::read_volatile(self.creg(GICC_IAR)) }
    }

    pub fn eoi(&self, iar: u32) {
        unsafe {
            ptr::write_volatile(self.creg(GICC_EOIR), iar);
        }
    }
}
