//! The i.MX Messaging Unit, in the layout i.MX6SX and i.MX7 share.
//!
//! Two cores that share memory still need a way to say "look at it".
//! Without one, a core waiting on shared state has to wake up and check
//! by itself, and the interval it chooses is latency it adds to every
//! message. The MU is the SoC's answer: a small block with two sides,
//! one per core, where a write on one side raises an interrupt on the
//! other.
//!
//! It can carry data too, four registers each way, and this driver
//! deliberately does not. The payload already lives in shared memory,
//! where it can be any size and needs no protocol; the only thing the
//! other core is missing is the knowledge that it is there. So only the
//! general-purpose interrupts are used, as a pure doorbell.
//!
//! Sides are symmetric and this type does not know which one it is:
//! `ring` sets a request bit here, the hardware raises the matching
//! pending bit *over there*, and the two cores each hold their own side.
//!
//! Register offsets and bit positions follow the i.MX7D reference
//! manual, cross-checked against Linux's `imx-mailbox` driver for the
//! `imx6sx` configuration this part uses.

use core::ptr::{read_volatile, write_volatile};

/// Transmit and receive data registers, unused here.
const _TR: usize = 0x00;
const _RR: usize = 0x10;
/// Status: the pending bits, write-1-to-clear.
const SR: usize = 0x20;
/// Control: the request and enable bits.
const CR: usize = 0x24;

/// How many general-purpose interrupts a side has.
pub const DOORBELLS: u32 = 4;

/// NXP numbers these from the top of the field, so index 0 is the
/// highest bit: GIR0 is bit 19, GIP0 and GIE0 are bit 31.
const fn gir(n: u32) -> u32 {
    1 << (16 + (3 - n))
}
const fn gip(n: u32) -> u32 {
    1 << (28 + (3 - n))
}
const fn gie(n: u32) -> u32 {
    1 << (28 + (3 - n))
}

pub struct Mu {
    base: usize,
}

impl Mu {
    /// # Safety
    /// `base` must be one side of an MU block, mapped as device memory.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn r(&self, off: usize) -> u32 {
        // SAFETY: the base is this side's register block.
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn w(&self, off: usize, v: u32) {
        // SAFETY: as above.
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// Ring doorbell `n` on the *other* side.
    ///
    /// The request bit stays set until that side acknowledges, so a
    /// second ring before the first is collected is not lost, it is
    /// simply the same ring. That suits a doorbell exactly: the message
    /// is "there is something to look at", and two of them are one.
    pub fn ring(&self, n: u32) {
        if n < DOORBELLS {
            self.w(CR, self.r(CR) | gir(n));
        }
    }

    /// Let doorbell `n` from the other side raise this core's interrupt.
    pub fn listen(&self, n: u32) {
        if n < DOORBELLS {
            self.w(CR, self.r(CR) | gie(n));
        }
    }

    /// Whether doorbell `n` is ringing here.
    pub fn pending(&self, n: u32) -> bool {
        n < DOORBELLS && self.r(SR) & gip(n) != 0
    }

    /// Every doorbell ringing here, as a bitmask over `0..DOORBELLS`.
    pub fn pending_mask(&self) -> u32 {
        let sr = self.r(SR);
        (0..DOORBELLS).filter(|&n| sr & gip(n) != 0).map(|n| 1 << n).sum()
    }

    /// Acknowledge doorbell `n`: write-1-to-clear, which also releases
    /// the requesting side's bit. Until this happens the interrupt is
    /// level-high and would be taken again immediately.
    pub fn ack(&self, n: u32) {
        if n < DOORBELLS {
            self.w(SR, gip(n));
        }
    }

    /// Acknowledge every doorbell ringing here, and report which.
    pub fn ack_all(&self) -> u32 {
        let mask = self.pending_mask();
        for n in 0..DOORBELLS {
            if mask & (1 << n) != 0 {
                self.ack(n);
            }
        }
        mask
    }

    /// `(status, control)` as the hardware holds them, for bring-up.
    pub fn raw(&self) -> (u32, u32) {
        (self.r(SR), self.r(CR))
    }
}
