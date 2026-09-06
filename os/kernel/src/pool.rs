//! Fixed-block memory pool: allocate and free same-size blocks from a
//! static backing store, in constant time, with no heap anywhere. The
//! deliberate answer to "dynamic-ish memory" in a kernel whose design
//! rule is that all storage is declared: a pool's capacity is visible
//! in its type, exhaustion is an `Option`, and freeing is `Drop`.
//!
//! `try_alloc` is ISR-safe; `alloc` blocks until a block frees.

use core::cell::{Cell, UnsafeCell};
use core::ops::{Deref, DerefMut};

use crate::sched;
use crate::waitset::WaitSet;

pub struct Pool<const BS: usize, const N: usize> {
    storage: UnsafeCell<[[u8; BS]; N]>,
    /// Bit i set = block i free.
    free: Cell<u32>,
    waiters: WaitSet,
}

// SAFETY: bookkeeping only inside sched::with_irqs_off sections; each
// block's storage is referenced exclusively by its live Block handle.
unsafe impl<const BS: usize, const N: usize> Sync for Pool<BS, N> {}

impl<const BS: usize, const N: usize> Pool<BS, N> {
    pub const fn new() -> Self {
        assert!(N >= 1 && N <= 32);
        Self {
            storage: UnsafeCell::new([[0; BS]; N]),
            free: Cell::new(if N == 32 { u32::MAX } else { (1 << N) - 1 }),
            waiters: WaitSet::new(),
        }
    }

    /// Take the lowest free block's index. Irq-off required.
    fn take(&self) -> Option<usize> {
        let free = self.free.get();
        if free == 0 {
            return None;
        }
        let idx = free.trailing_zeros() as usize;
        self.free.set(free & !(1 << idx));
        Some(idx)
    }

    /// A block, or `None` when the pool is exhausted. ISR-safe.
    pub fn try_alloc(&'static self) -> Option<Block<BS, N>> {
        sched::with_irqs_off(|_| self.take()).map(|idx| Block { pool: self, idx })
    }

    /// A block, waiting for one to be freed if necessary.
    pub fn alloc(&'static self) -> Block<BS, N> {
        let idx = self
            .waiters
            .wait(None, |_| self.take())
            .expect("an untimed wait only returns on success");
        Block { pool: self, idx }
    }

    pub fn free_count(&self) -> usize {
        sched::with_irqs_off(|_| self.free.get().count_ones() as usize)
    }
}

/// An owned block; freeing is dropping.
pub struct Block<const BS: usize, const N: usize> {
    pool: &'static Pool<BS, N>,
    idx: usize,
}

impl<const BS: usize, const N: usize> Deref for Block<BS, N> {
    type Target = [u8; BS];
    fn deref(&self) -> &[u8; BS] {
        // SAFETY: the allocation bitmap guarantees exclusive ownership
        // of this index while the Block lives.
        unsafe { &(*self.pool.storage.get())[self.idx] }
    }
}

impl<const BS: usize, const N: usize> DerefMut for Block<BS, N> {
    fn deref_mut(&mut self) -> &mut [u8; BS] {
        // SAFETY: as above.
        unsafe { &mut (*self.pool.storage.get())[self.idx] }
    }
}

impl<const BS: usize, const N: usize> Drop for Block<BS, N> {
    fn drop(&mut self) {
        sched::with_irqs_off(|cs| {
            self.pool.free.set(self.pool.free.get() | 1 << self.idx);
            self.pool.waiters.wake_one(cs);
        });
    }
}
