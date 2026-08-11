//! A byte ring for a NON-coherent producer/consumer pair: one side
//! writes uncached (a Cortex-M companion core, a DMA engine), the
//! other reads through an enabled data cache (an application core).
//! First user: the i.MX7's M4-to-A7 console. Unlike the kernel's
//! `ByteRing` (which assumes coherent or uncached-both-sides memory),
//! every mutable word here owns a full cache line, and the consumer
//! does explicit invalidate/clean around its accesses:
//!
//! - producer owns `head` and the data bytes (uncached: plain
//!   volatile writes are immediately visible in DRAM),
//! - consumer owns `tail` (written through the cache, then CLEANED
//!   so the producer sees consumed space),
//! - the consumer INVALIDATES the head line and the data span before
//!   reading, so it never consumes stale cached bytes.
//!
//! If head and tail shared a line, the A7's clean of its tail write
//! could write back a stale head over the M4's newer one: the classic
//! non-coherent ring corruption, avoided by layout.

use core::ptr::{read_volatile, write_volatile};

const LINE: usize = 64;
const MAGIC_OFF: usize = 0; // consumer-owned (written once at reset)
const HEAD_OFF: usize = LINE; // producer-owned line
const TAIL_OFF: usize = 2 * LINE; // consumer-owned line
const DATA_OFF: usize = 3 * LINE;
pub const DATA_LEN: usize = 4096;
/// Total footprint of one ring in the shared region.
pub const RING_SIZE: usize = DATA_OFF + DATA_LEN;

const MAGIC: u32 = 0x4D34_5247; // "M4RG"

pub struct NcRing {
    base: usize,
}

impl NcRing {
    /// # Safety
    /// `base` must point at `RING_SIZE` bytes of RAM both cores can
    /// address, used by exactly one producer and one consumer.
    pub const unsafe fn at(base: usize) -> NcRing {
        NcRing { base }
    }

    fn r32(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn w32(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    // ---- consumer side (cached) --------------------------------------------

    /// Zero the ring and publish the magic. Call before releasing the
    /// producer core; `clean` writes the lines back to DRAM.
    pub fn reset(&self, clean: fn(usize, usize)) {
        for off in (0..RING_SIZE).step_by(4) {
            self.w32(off, 0);
        }
        self.w32(MAGIC_OFF, MAGIC);
        clean(self.base, RING_SIZE);
    }

    /// Pull whatever the producer has published into `out`, returning
    /// the byte count. `inv` invalidates cached lines before reads,
    /// `clean` writes the consumed-index update back.
    pub fn drain(&self, inv: fn(usize, usize), clean: fn(usize, usize), out: &mut [u8]) -> usize {
        inv(self.base + HEAD_OFF, LINE);
        let head = self.r32(HEAD_OFF) as usize;
        let tail = self.r32(TAIL_OFF) as usize;
        if head == tail {
            return 0;
        }
        // The producer only ever moves head forward; invalidate the
        // whole data area once rather than chasing the wrap split.
        inv(self.base + DATA_OFF, DATA_LEN);
        let n = (head.wrapping_sub(tail)).min(out.len()).min(DATA_LEN);
        for (i, b) in out.iter_mut().take(n).enumerate() {
            *b = unsafe {
                read_volatile((self.base + DATA_OFF + (tail + i) % DATA_LEN) as *const u8)
            };
        }
        self.w32(TAIL_OFF, (tail + n) as u32);
        clean(self.base + TAIL_OFF, LINE);
        n
    }

    // ---- producer side (uncached) ------------------------------------------

    /// True once the consumer has initialized the ring: the producer's
    /// boot gate, exactly like the DISCO's log ring.
    pub fn ready(&self) -> bool {
        self.r32(MAGIC_OFF) == MAGIC
    }

    /// Push one byte; drops when full (a stalled consumer must never
    /// wedge the producer's kernel).
    pub fn push(&self, b: u8) {
        let head = self.r32(HEAD_OFF) as usize;
        let tail = self.r32(TAIL_OFF) as usize;
        if head.wrapping_sub(tail) >= DATA_LEN {
            return;
        }
        unsafe {
            write_volatile((self.base + DATA_OFF + head % DATA_LEN) as *mut u8, b);
        }
        // The byte must be visible before the index says it exists
        // (rtt.rs fences the same pattern); on the in-order M4 with
        // uncached memory this is free, on anything with a write
        // buffer it is the difference between a log and garbage.
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.w32(HEAD_OFF, (head + 1) as u32);
    }
}
