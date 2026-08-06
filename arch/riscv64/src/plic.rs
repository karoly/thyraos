//! RISC-V Platform-Level Interrupt Controller.
//!
//! Lives in the arch crate, not in `drivers/`, for the same reason
//! aarch64 pokes its own GIC: the interrupt controller is part of how
//! the architecture delivers traps, and a RISC-V image must not have
//! to link four vendor driver families to reach one. Doing that took
//! the Duo S image from 68 KB to 219 KB before this moved.
//!
//! The PLIC is the external-interrupt controller every RISC-V SoC of
//! any size carries: peripherals wire into it, and it routes one
//! "external interrupt" per context to a hart. Local interrupts (the
//! timer, the software interrupt) do not go through it at all.
//!
//! Register map, from the RISC-V PLIC specification. Every offset is
//! from the controller's base:
//!
//! | what | offset | stride |
//! | --- | --- | --- |
//! | priority of source `s` | `4 * s` | one word per source |
//! | pending bits | `0x1000` | one bit per source |
//! | enable bits for context `c` | `0x2000 + c * 0x80` | one bit per source |
//! | priority threshold for `c` | `0x20_0000 + c * 0x1000` | |
//! | claim and complete for `c` | `0x20_0004 + c * 0x1000` | |
//!
//! Source 0 does not exist: its bit is hardwired to zero, and the
//! claim register returns 0 to mean "nothing pending". That is why
//! [`Plic::claim`] returns an `Option`.
//!
//! A **context** is a (hart, privilege level) pair, and the mapping is
//! per SoC rather than architectural: it comes from the `plic` node's
//! `interrupts-extended` list in the SoC's own device tree. Both
//! boards here follow the usual convention, where context 0 is hart 0
//! in M-mode and context 1 is hart 0 in S-mode. ThyraOS runs in S-mode
//! under OpenSBI, so it wants context 1.
//!
//! **T-Head parts need a delegation bit set before S-mode may touch
//! the PLIC at all.** On a C906 or C910 the controller has a
//! non-standard control register at `0x1F_FFFC`, and until bit 0 of it
//! is set, S-mode accesses do not take effect: writes are dropped and
//! reads come back as zero. It is an M-mode register, so a kernel in
//! S-mode cannot set it and depends on firmware having done so. Linux
//! carries this as the `thead,c900-plic` compatible and OpenSBI sets
//! the bit in `thead_plic_plat_init`. [`Plic::s_mode_access_works`]
//! tests for it rather than assuming, because the failure mode is
//! otherwise a controller that silently ignores everything.

use core::ptr::{read_volatile, write_volatile};

const PENDING: usize = 0x1000;
const ENABLE: usize = 0x2000;
const ENABLE_STRIDE: usize = 0x80;
const CONTEXT: usize = 0x20_0000;
const CONTEXT_STRIDE: usize = 0x1000;
const THRESHOLD: usize = 0x00;
const CLAIM: usize = 0x04;

/// The T-Head control register that delegates access to S-mode.
/// Writable from M-mode only; see the module docs.
pub const THEAD_CTRL: usize = 0x1F_FFFC;

pub struct Plic {
    base: usize,
}

impl Plic {
    /// # Safety
    /// `base` must be the PLIC's MMIO base for the lifetime of the program.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    #[inline]
    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    /// Open the gate for `context`: a threshold of 0 lets through any
    /// source whose priority is above 0, which is every source this
    /// driver enables. Call once per context before enabling sources.
    pub fn init_context(&self, context: usize) {
        unsafe {
            write_volatile(self.reg(CONTEXT + context * CONTEXT_STRIDE + THRESHOLD), 0);
        }
    }

    /// Whether S-mode can actually drive this controller.
    ///
    /// Writes a threshold, reads it back, and restores what was there.
    /// On a T-Head part whose firmware never set the delegation bit,
    /// the write is dropped and the read returns 0, so this returns
    /// false and the caller can say so instead of silently taking no
    /// interrupts. On a controller that works, the value comes back.
    pub fn s_mode_access_works(&self, context: usize) -> bool {
        let r = self.reg(CONTEXT + context * CONTEXT_STRIDE + THRESHOLD);
        unsafe {
            let saved = read_volatile(r);
            write_volatile(r, 7);
            let seen = read_volatile(r);
            write_volatile(r, saved);
            seen == 7
        }
    }

    /// Route source `src` to `context` at `priority` (1 is the lowest
    /// that fires at all, since priority 0 means "never").
    pub fn enable(&self, context: usize, src: usize, priority: u32) {
        if src == 0 {
            return; // source 0 does not exist
        }
        unsafe {
            write_volatile(self.reg(src * 4), priority.max(1));
            let word = self.reg(ENABLE + context * ENABLE_STRIDE + (src / 32) * 4);
            write_volatile(word, read_volatile(word) | (1 << (src % 32)));
        }
    }

    /// Stop routing `src` to `context`.
    pub fn disable(&self, context: usize, src: usize) {
        if src == 0 {
            return;
        }
        unsafe {
            let word = self.reg(ENABLE + context * ENABLE_STRIDE + (src / 32) * 4);
            write_volatile(word, read_volatile(word) & !(1 << (src % 32)));
        }
    }

    /// Take the highest-priority pending source for `context`, or
    /// `None` if nothing is pending. Claiming masks the source until
    /// the matching [`Plic::complete`].
    pub fn claim(&self, context: usize) -> Option<u32> {
        let id = unsafe { read_volatile(self.reg(CONTEXT + context * CONTEXT_STRIDE + CLAIM)) };
        (id != 0).then_some(id)
    }

    /// Tell the controller the source is handled and may fire again.
    /// The value written must be the id that [`Plic::claim`] returned;
    /// the controller ignores anything else.
    pub fn complete(&self, context: usize, src: u32) {
        unsafe {
            write_volatile(self.reg(CONTEXT + context * CONTEXT_STRIDE + CLAIM), src);
        }
    }

    /// Whether `src` is pending, for diagnostics.
    pub fn is_pending(&self, src: usize) -> bool {
        unsafe { read_volatile(self.reg(PENDING + (src / 32) * 4)) & (1 << (src % 32)) != 0 }
    }
}
