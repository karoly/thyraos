//! ARM GICv3 distributor + redistributor (the MMIO half).
//!
//! Each core has a redistributor frame owning its private interrupts:
//! SGIs 0 to 15 and PPIs 16 to 31. SPIs from 32 up belong to the
//! distributor.
//! The CPU interface is `ICC_*_EL1` system registers and lives in
//! `arch/aarch64`, keeping this crate buildable for every target.
//!
//! Covers timer PPIs and ordinary SPIs. LPIs and the ITS are not modelled.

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
    /// distributor. `GICD_CTLR` is read-modify-written, since firmware
    /// has usually configured it already.
    pub fn init(&self) {
        unsafe {
            // Routes nothing until ProcessorSleep is cleared and
            // ChildrenAsleep goes low.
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

    /// Claim every SGI and PPI for Group 1 Non-secure.
    ///
    /// Writes the register whole rather than read-modify-write: with two
    /// security states `GICR_IGROUPR0` can read as zero from Non-secure
    /// even when writes land, and preserving unseen bits would leave
    /// interrupts in Group 0, which `ICC_IGRPEN1_EL1` never delivers.
    pub fn private_to_group1(&self) {
        unsafe {
            ptr::write_volatile(self.rreg(GICR_IGROUPR0), !0);
        }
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
