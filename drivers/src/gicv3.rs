//! ARM GICv3 distributor + redistributor.
//!
//! GICv3 splits the controller differently from v2: the per-core CPU
//! interface moved out of MMIO into system registers (`ICC_*_EL1`), and
//! each core gained a **redistributor** frame that owns its private
//! interrupts (SGIs 0–15, PPIs 16–31). Only the MMIO half lives here —
//! the system-register half is architecture-specific and belongs in
//! `arch/aarch64`, so this crate stays buildable for every target.
//!
//! Enough for a timer PPI and ordinary SPIs; LPIs/ITS are not modelled.

use core::ptr;

// Distributor.
const GICD_CTLR: usize = 0x0000;
const GICD_IGROUPR: usize = 0x0080;
const GICD_ISENABLER: usize = 0x0100;
const GICD_ICENABLER: usize = 0x0180;
const GICD_IPRIORITYR: usize = 0x0400;

const GICD_CTLR_ARE_NS: u32 = 1 << 4;
const GICD_CTLR_ENABLE_GRP1: u32 = 1 << 1;

// Redistributor: an RD_base frame followed by an SGI_base frame 64 KiB up.
const GICR_WAKER: usize = 0x0014;
const GICR_SGI_OFFSET: usize = 0x1_0000;
const GICR_IGROUPR0: usize = GICR_SGI_OFFSET + 0x0080;
const GICR_ISENABLER0: usize = GICR_SGI_OFFSET + 0x0100;
const GICR_ICENABLER0: usize = GICR_SGI_OFFSET + 0x0180;
const GICR_IPRIORITYR: usize = GICR_SGI_OFFSET + 0x0400;

const GICR_WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
const GICR_WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;

/// INTIDs at or above this are special (1023 = spurious); never EOI them.
pub const SPURIOUS: u32 = 1020;

/// Interrupts below this ID are the redistributor's business (SGIs and
/// PPIs); at or above it they are SPIs owned by the distributor.
const PRIVATE_INTIDS: u32 = 32;

pub struct GicV3 {
    gicd: usize,
    /// This core's redistributor RD_base frame.
    gicr: usize,
}

impl GicV3 {
    /// # Safety
    /// `gicd` must be a GICv3 distributor and `gicr` **this core's**
    /// redistributor frame, both mapped as device memory.
    pub const unsafe fn new(gicd: usize, gicr: usize) -> Self {
        Self { gicd, gicr }
    }

    fn dreg(&self, off: usize) -> *mut u32 {
        (self.gicd + off) as *mut u32
    }

    fn rreg(&self, off: usize) -> *mut u32 {
        (self.gicr + off) as *mut u32
    }

    /// Wake this core's redistributor and enable Group 1 on the
    /// distributor. Firmware has usually configured the distributor
    /// already, so the control register is read-modify-written rather
    /// than overwritten.
    pub fn init(&self) {
        unsafe {
            // A redistributor comes out of reset asleep and routes
            // nothing until ProcessorSleep is cleared.
            let mut waker = ptr::read_volatile(self.rreg(GICR_WAKER));
            waker &= !GICR_WAKER_PROCESSOR_SLEEP;
            ptr::write_volatile(self.rreg(GICR_WAKER), waker);
            while ptr::read_volatile(self.rreg(GICR_WAKER)) & GICR_WAKER_CHILDREN_ASLEEP != 0 {}

            let ctlr = ptr::read_volatile(self.dreg(GICD_CTLR));
            ptr::write_volatile(
                self.dreg(GICD_CTLR),
                ctlr | GICD_CTLR_ARE_NS | GICD_CTLR_ENABLE_GRP1,
            );
        }
    }

    /// Claim every SGI and PPI for Group 1 Non-secure, which is what Linux's
    /// GICv3 driver does in `gic_cpu_init`. A read-modify-write is no good
    /// here: on a two-security-state GIC these registers can read back as
    /// zero from Non-secure even when the write lands, so preserving bits
    /// we cannot see would leave the timer PPI in Group 0 — where
    /// `ICC_IGRPEN1_EL1` never delivers it.
    pub fn private_to_group1(&self) {
        unsafe {
            ptr::write_volatile(self.rreg(GICR_IGROUPR0), !0);
        }
    }

    /// Read back the private-interrupt group assignment (diagnostics).
    pub fn igroupr0(&self) -> u32 {
        unsafe { ptr::read_volatile(self.rreg(GICR_IGROUPR0)) }
    }

    /// Route an interrupt to Group 1 (so `ICC_IGRPEN1_EL1` gates it),
    /// give it a priority that passes the mask, and unmask it.
    pub fn enable(&self, intid: u32) {
        let (bit, idx) = (intid % 32, intid / 32);
        unsafe {
            if intid < PRIVATE_INTIDS {
                let g = ptr::read_volatile(self.rreg(GICR_IGROUPR0));
                ptr::write_volatile(self.rreg(GICR_IGROUPR0), g | (1 << bit));
                ptr::write_volatile(
                    (self.gicr + GICR_IPRIORITYR + intid as usize) as *mut u8,
                    0x00,
                );
                ptr::write_volatile(self.rreg(GICR_ISENABLER0), 1 << bit);
            } else {
                let off = GICD_IGROUPR + idx as usize * 4;
                let g = ptr::read_volatile(self.dreg(off));
                ptr::write_volatile(self.dreg(off), g | (1 << bit));
                ptr::write_volatile(
                    (self.gicd + GICD_IPRIORITYR + intid as usize) as *mut u8,
                    0x00,
                );
                ptr::write_volatile(self.dreg(GICD_ISENABLER + idx as usize * 4), 1 << bit);
            }
        }
    }

    /// Mask a line (used to stop an unowned source storming).
    pub fn disable(&self, intid: u32) {
        let (bit, idx) = (intid % 32, intid / 32);
        unsafe {
            if intid < PRIVATE_INTIDS {
                ptr::write_volatile(self.rreg(GICR_ICENABLER0), 1 << bit);
            } else {
                ptr::write_volatile(self.dreg(GICD_ICENABLER + idx as usize * 4), 1 << bit);
            }
        }
    }
}
