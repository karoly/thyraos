//! [`AtomicHook`]: a lock-free slot for a single `fn` pointer.
//!
//! The kernel wires up its platform seams (the console's `putc`, the
//! cross-core kick, the ABI led/thread-table backends) by publishing a
//! bare function pointer that other code later loads and calls. Storing a
//! `fn` in an atomic means a `usize` round-trip with a `transmute` on the
//! way out; this type confines that one `unsafe` to a single place and
//! hands callers a typed `Option<F>` instead of an open-coded cast at
//! every site.

use core::marker::PhantomData;
use core::mem;
use core::sync::atomic::{AtomicUsize, Ordering};

/// A slot holding an optional `fn` pointer of type `F`.
///
/// `F` must be a bare function-pointer type (`fn(..) -> ..`): those are
/// word-sized with no padding or niche, so the value stores in a single
/// atomic word and `0` stands in for "unset" (no function lives at
/// address 0). Set once during bring-up, read on the hot path.
pub struct AtomicHook<F: Copy> {
    raw: AtomicUsize,
    _marker: PhantomData<F>,
}

// SAFETY: the slot is a plain atomic word; `F` is a fn pointer, which is
// `Send + Sync`. The `PhantomData<F>` would otherwise borrow `F`'s auto
// traits, which is why these are spelled out.
unsafe impl<F: Copy> Send for AtomicHook<F> {}
unsafe impl<F: Copy> Sync for AtomicHook<F> {}

impl<F: Copy> AtomicHook<F> {
    /// An empty slot. `const` so it can live in a `static`.
    pub const fn new() -> Self {
        Self {
            raw: AtomicUsize::new(0),
            _marker: PhantomData,
        }
    }

    /// Publish `f`. Set once at bring-up in practice; a later `set` wins.
    pub fn set(&self, f: F) {
        // `F` must be word-sized so it fits the slot and round-trips
        // cleanly; anything else is a caller bug, caught here at install.
        assert!(mem::size_of::<F>() == mem::size_of::<usize>());
        // SAFETY: `F` is a word-sized fn pointer (asserted), with no
        // padding or niche the round-trip could corrupt.
        let raw: usize = unsafe { mem::transmute_copy(&f) };
        self.raw.store(raw, Ordering::Release);
    }

    /// The published fn, or `None` if nothing has been set yet.
    ///
    /// Relaxed load on purpose: the slot holds a pointer to code that
    /// already exists, published with `Release`; a reader needs only the
    /// pointer value (calling it is a control dependency), so no acquire
    /// barrier is owed. This keeps the hottest kernel paths that read a
    /// hook (the per-core critical section) free of a `dmb`.
    #[inline(always)]
    pub fn get(&self) -> Option<F> {
        match self.raw.load(Ordering::Relaxed) {
            0 => None,
            // SAFETY: a non-zero slot was written by `set`, which stored a
            // valid word-sized `F`; reading it back as `F` is exact.
            raw => Some(unsafe { mem::transmute_copy(&raw) }),
        }
    }

    /// Whether a hook is installed, without materializing it.
    #[inline(always)]
    pub fn is_set(&self) -> bool {
        self.raw.load(Ordering::Relaxed) != 0
    }
}

impl<F: Copy> Default for AtomicHook<F> {
    fn default() -> Self {
        Self::new()
    }
}
