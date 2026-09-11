//! Read-modify-write on a part that cannot do it.
//!
//! ARMv6-M (Cortex-M0, M0+) has no load-exclusive/store-exclusive pair,
//! so the atomic read-modify-write operations do not exist there:
//! `fetch_add`, `swap` and `compare_exchange` are simply absent from
//! the core types, and code that calls them does not compile. Plain
//! loads and stores are still atomic, which is why the types
//! themselves are there.
//!
//! Every such operation in this kernel goes through this module.
//! Where the instructions exist it is the instruction, inlined, and
//! costs nothing. Where they do not, it is the same sequence with
//! interrupts masked around it, which on a single-core part is exactly
//! as atomic: nothing else is executing.
//!
//! **Why this masks interrupts itself rather than calling the arch's
//! `irq_save`.** Those come through a hook installed during
//! `sched::init`, and several of these operations run before that (the
//! tick counter, a task claiming its slot). A hook that is not yet set
//! would leave the sequence unprotected precisely while a board is
//! still deciding what it is. On the one architecture that needs this,
//! masking is two architectural instructions, always available, so the
//! module uses them directly.
//!
//! It follows that this is sound only while such a part is
//! single-core, which every ARMv6-M part is: the architecture has no
//! multiprocessing extensions at all.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering};

/// Interrupts masked for the duration of `f`.
///
/// The `cfg` is on the operations rather than here: a target with real
/// instructions never reaches this function, and one without it has
/// PRIMASK.
#[cfg(not(target_has_atomic = "8"))]
#[inline(always)]
fn locked<R>(f: impl FnOnce() -> R) -> R {
    let primask: u32;
    // SAFETY: reading and restoring PRIMASK on an ARMv6-M core, which
    // is the only configuration that compiles this.
    unsafe {
        core::arch::asm!("mrs {}, primask", "cpsid i", out(reg) primask, options(nomem, nostack));
    }
    let r = f();
    if primask == 0 {
        // SAFETY: as above; only re-enables what was enabled before.
        unsafe {
            core::arch::asm!("cpsie i", options(nomem, nostack));
        }
    }
    r
}

/// Generates one operation twice: the instruction where it exists, the
/// masked sequence where it does not. The `Ordering` is honoured by
/// the real implementation and irrelevant to the other, where the
/// masking is the ordering.
macro_rules! rmw {
    ($(#[$doc:meta])* $name:ident, $ty:ty, $atomic:ty, $width:literal, $method:ident, |$old:ident, $arg:ident| $body:expr) => {
        $(#[$doc])*
        #[inline(always)]
        pub fn $name(a: &$atomic, $arg: $ty, order: Ordering) -> $ty {
            #[cfg(target_has_atomic = $width)]
            {
                a.$method($arg, order)
            }
            #[cfg(not(target_has_atomic = $width))]
            {
                let _ = order;
                locked(|| {
                    let $old = a.load(Ordering::Relaxed);
                    a.store($body, Ordering::Relaxed);
                    $old
                })
            }
        }
    };
}

rmw!(
    /// `a |= v`, returning the previous value.
    or_usize, usize, AtomicUsize, "ptr", fetch_or, |old, v| old | v
);
rmw!(
    /// `a &= v`, returning the previous value.
    and_usize, usize, AtomicUsize, "ptr", fetch_and, |old, v| old & v
);
rmw!(
    /// `a += v` (wrapping), returning the previous value.
    add_usize, usize, AtomicUsize, "ptr", fetch_add, |old, v| old.wrapping_add(v)
);
rmw!(
    /// `a -= v` (wrapping), returning the previous value.
    sub_usize, usize, AtomicUsize, "ptr", fetch_sub, |old, v| old.wrapping_sub(v)
);
rmw!(
    /// `a += v` (wrapping), returning the previous value.
    add_u32, u32, AtomicU32, "32", fetch_add, |old, v| old.wrapping_add(v)
);
rmw!(
    /// `a &= v`, returning the previous value.
    and_u32, u32, AtomicU32, "32", fetch_and, |old, v| old & v
);
rmw!(
    /// Write `v`, returning the previous value.
    swap_bool, bool, AtomicBool, "8", swap, |old, v| { let _ = old; v }
);
rmw!(
    /// Write `v`, returning the previous value.
    swap_usize, usize, AtomicUsize, "ptr", swap, |old, v| { let _ = old; v }
);
rmw!(
    /// Write `v`, returning the previous value.
    swap_u32, u32, AtomicU32, "32", swap, |old, v| { let _ = old; v }
);
rmw!(
    /// `a += v` (wrapping), returning the previous value.
    add_u8, u8, AtomicU8, "8", fetch_add, |old, v| old.wrapping_add(v)
);

/// Store `new` if the value is `current`; returns the value found,
/// which equals `current` exactly when the store happened.
///
/// The single-success/failure ordering pair of the real call collapses
/// to one here, as it must: the masked sequence has one ordering,
/// which is the mask.
#[inline(always)]
pub fn compare_exchange_u32(
    a: &AtomicU32,
    current: u32,
    new: u32,
    success: Ordering,
    failure: Ordering,
) -> Result<u32, u32> {
    #[cfg(target_has_atomic = "32")]
    {
        a.compare_exchange(current, new, success, failure)
    }
    #[cfg(not(target_has_atomic = "32"))]
    {
        let (_, _) = (success, failure);
        locked(|| {
            let old = a.load(Ordering::Relaxed);
            if old == current {
                a.store(new, Ordering::Relaxed);
                Ok(old)
            } else {
                Err(old)
            }
        })
    }
}

/// The weak form, which on a part with the instructions may fail
/// spuriously and on a part without them cannot.
#[inline(always)]
pub fn compare_exchange_weak_usize(
    a: &AtomicUsize,
    current: usize,
    new: usize,
    success: Ordering,
    failure: Ordering,
) -> Result<usize, usize> {
    #[cfg(target_has_atomic = "ptr")]
    {
        a.compare_exchange_weak(current, new, success, failure)
    }
    #[cfg(not(target_has_atomic = "ptr"))]
    {
        let (_, _) = (success, failure);
        locked(|| {
            let old = a.load(Ordering::Relaxed);
            if old == current {
                a.store(new, Ordering::Relaxed);
                Ok(old)
            } else {
                Err(old)
            }
        })
    }
}
