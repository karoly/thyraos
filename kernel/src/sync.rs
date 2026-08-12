//! Blocking synchronization primitives: [`Mutex`] (with priority
//! inheritance) and counting [`Semaphore`].
//!
//! Contention blocks the thread (it leaves the run queue) instead of
//! spinning. All internal state is guarded by the scheduler's irq-off
//! critical sections, which is the locking discipline on a single-core
//! image; a multi-core image adds the big kernel lock underneath.
//!
//! **Priority inheritance**: when a thread blocks on a mutex held by a
//! lower-priority owner, the owner's effective priority is boosted to the
//! waiter's, transitively along `blocked_on` chains (A waits on B waits on
//! C boosts C). Unlock releases the mutex and wakes the highest-priority
//! waiter, which re-acquires on retry (it outranks everyone it was queued
//! with, so it wins the race except against same-priority bargers).
//! Boosts drop when a thread releases its last held mutex, and
//! slightly conservative (a thread holding two mutexes stays boosted until
//! both are released) in exchange for O(1) state.

use core::cell::{Cell, UnsafeCell};
use core::ops::{Deref, DerefMut};

use crate::sched::{self, MAX_THREADS};

/// The non-generic mutex core; also what `Tcb::blocked_on` points at.
pub struct RawMutex {
    /// Owning thread id + 1; 0 = free.
    owner: Cell<usize>,
    /// Bitmask of blocked waiter thread ids.
    waiters: Cell<u32>,
}

// SAFETY: only touched inside sched::with_irqs_off critical sections.
unsafe impl Sync for RawMutex {}

impl RawMutex {
    pub const fn new() -> Self {
        Self {
            owner: Cell::new(0),
            waiters: Cell::new(0),
        }
    }

    pub(crate) fn owner_idx(&self) -> Option<usize> {
        self.owner.get().checked_sub(1)
    }
}

/// Boost `thread`'s effective priority to at least `prio`, following the
/// blocked-on chain so nested waits propagate. Irq-off required.
unsafe fn boost_chain(cs: &mut sched::Cs, mut thread: usize, prio: u8) {
    loop {
        let t = cs.tcb(thread);
        if t.prio <= prio {
            return; // already as urgent or more
        }
        t.prio = prio;
        match t.blocked_on.as_ref().and_then(|m| m.owner_idx()) {
            Some(next_owner) => thread = next_owner,
            None => return,
        }
    }
}

pub(crate) fn highest_prio_waiter(cs: &sched::Cs, mask: u32) -> Option<usize> {
    let mut best = None;
    let mut best_prio = u16::MAX;
    for i in 0..MAX_THREADS {
        if mask & (1 << i) != 0 && (cs.tcb_ref(i).prio as u16) < best_prio {
            best_prio = cs.tcb_ref(i).prio as u16;
            best = Some(i);
        }
    }
    best
}

pub struct Mutex<T> {
    raw: RawMutex,
    data: UnsafeCell<T>,
}

// SAFETY: exclusion is enforced by RawMutex under irq-off sections.
unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(data: T) -> Self {
        Self {
            raw: RawMutex::new(),
            data: UnsafeCell::new(data),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        loop {
            let acquired = sched::with_irqs_off(|cs| unsafe {
                let me = sched::current_idx();
                // Re-entrant locking is a hard error in every build:
                // the debug_assert it replaces let release builds
                // "succeed", handing out a second guard aliasing the
                // first's &mut (review finding on lock semantics). A
                // loud panic beats silent aliasing or a quiet
                // self-deadlock.
                if self.raw.owner.get() == me + 1 {
                    panic!("reentrant mutex lock by '{}'", cs.tcb_ref(me).name);
                }
                if self.raw.owner.get() == 0 {
                    self.raw.owner.set(me + 1);
                    cs.tcb(me).held_locks += 1;
                    return true;
                }
                // Contended: inherit our priority down the owner chain,
                // enqueue, block. Unlock releases the mutex and wakes the
                // top waiter, who re-acquires via the fast path on retry:
                // no direct handoff, so `owner == me` can only ever mean
                // real reentrancy. `blocked_on` stays set until the
                // unlocker clears it, keeping transitive boost chains
                // intact even on deferred-switch arches (where the actual
                // suspend happens after this closure returns).
                let my_prio = cs.tcb_ref(me).prio;
                boost_chain(cs, self.raw.owner.get() - 1, my_prio);
                self.raw.waiters.set(self.raw.waiters.get() | 1 << me);
                cs.tcb(me).blocked_on = &self.raw;
                sched::block_current();
                false
            });
            if acquired {
                return MutexGuard { mutex: self };
            }
            // Retry outside the critical section (deferred-switch arches
            // actually suspend here; see sched's blocking-loop contract).
        }
    }
}

pub struct MutexGuard<'a, T> {
    mutex: &'a Mutex<T>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        let raw = &self.mutex.raw;
        sched::with_irqs_off(|cs| unsafe {
            let me = sched::current_idx();
            debug_assert!(raw.owner.get() == me + 1, "unlock by non-owner");
            cs.tcb(me).held_locks -= 1;
            if cs.tcb(me).held_locks == 0 {
                let base = cs.tcb_ref(me).base_prio;
                cs.tcb(me).prio = base;
            }
            raw.owner.set(0);
            let mask = raw.waiters.get();
            if let Some(next) = highest_prio_waiter(cs, mask) {
                raw.waiters.set(mask & !(1 << next));
                cs.tcb(next).blocked_on = core::ptr::null();
                // The woken waiter outranks (or ties) every other waiter,
                // so it re-acquires before anyone it was protecting
                // against; a same-priority barger is possible and benign.
                sched::unblock(next);
            }
        });
    }
}

/// Counting semaphore. No ownership, hence no priority inheritance;
/// `release` may be called from IRQ context (the classic signal-from-ISR).
pub struct Semaphore {
    count: Cell<u32>,
    waiters: Cell<u32>,
}

// SAFETY: only touched inside sched::with_irqs_off critical sections.
unsafe impl Sync for Semaphore {}

impl Semaphore {
    pub const fn new(initial: u32) -> Self {
        Self {
            count: Cell::new(initial),
            waiters: Cell::new(0),
        }
    }

    pub fn try_acquire(&self) -> bool {
        sched::with_irqs_off(|_| {
            let c = self.count.get();
            if c > 0 {
                self.count.set(c - 1);
                true
            } else {
                false
            }
        })
    }

    pub fn acquire(&self) {
        loop {
            let got = sched::with_irqs_off(|_| unsafe {
                let c = self.count.get();
                if c > 0 {
                    self.count.set(c - 1);
                    true
                } else {
                    self.waiters.set(self.waiters.get() | 1 << sched::current_idx());
                    sched::block_current();
                    false
                }
            });
            if got {
                return;
            }
        }
    }

    /// Like [`Semaphore::acquire`], but give up after `ticks` timer
    /// ticks: bounded blocking for callers that must not wait forever
    /// (a peer that may be dead, a device that may be absent). Polls at
    /// tick granularity like the other timed waits, so a timed
    /// acquirer does not join the priority-ordered waiter set; it
    /// competes for the count once per tick.
    pub fn acquire_timeout(&self, ticks: u32) -> bool {
        let deadline = crate::timer::ticks().wrapping_add(ticks);
        loop {
            if self.try_acquire() {
                return true;
            }
            if crate::timer::deadline_passed(deadline) {
                return false;
            }
            sched::sleep(1);
        }
    }

    pub fn release(&self) {
        sched::with_irqs_off(|cs| unsafe {
            let mask = self.waiters.get();
            match highest_prio_waiter(cs, mask) {
                None => self.count.set(self.count.get() + 1),
                Some(next) => {
                    self.waiters.set(mask & !(1 << next));
                    // Hand the permit directly: wake without incrementing,
                    // the waiter's retry loop re-checks... so credit it.
                    self.count.set(self.count.get() + 1);
                    sched::unblock(next);
                }
            }
        });
    }

    /// Forget all state: zero the count and wake (then forget) every
    /// waiter. For handle recyclers (the app ABI's destroy/create
    /// cycle): a recycled slot must not inherit the previous life's
    /// count or its dead owner's blocked waiters. Waiters that are
    /// still alive get one wakeup out of it; blocking on a semaphore
    /// being destroyed remains an application bug.
    pub fn reset(&self) {
        sched::with_irqs_off(|_| unsafe {
            self.count.set(0);
            let mask = self.waiters.replace(0);
            for i in 0..MAX_THREADS {
                if mask & (1 << i) != 0 {
                    sched::unblock(i);
                }
            }
        });
    }
}

/// Event flags: one 32-bit set several threads can wait on, for "wake
/// me when ANY of these happen" (or ALL). `set` is ISR-safe, so flags
/// are the natural fan-in point for interrupt sources: sensor-ready,
/// line-idle and shutdown can wake one loop without three semaphores.
///
/// `set` wakes every waiter; each re-checks its own mask and blocks
/// again if unsatisfied, so wake-ups are conservative, never lost.
pub struct EventFlags {
    bits: Cell<u32>,
    waiters: Cell<u32>,
}

// SAFETY: only touched inside sched::with_irqs_off critical sections.
unsafe impl Sync for EventFlags {}

impl EventFlags {
    pub const fn new(initial: u32) -> Self {
        Self { bits: Cell::new(initial), waiters: Cell::new(0) }
    }

    /// OR bits in and wake the waiters. Callable from IRQ context.
    pub fn set(&self, bits: u32) {
        sched::with_irqs_off(|_| unsafe {
            self.bits.set(self.bits.get() | bits);
            let mask = self.waiters.replace(0);
            for i in 0..MAX_THREADS {
                if mask & (1 << i) != 0 {
                    sched::unblock(i);
                }
            }
        });
    }

    /// Clear bits (waiters are not re-evaluated; clearing cannot
    /// satisfy a wait).
    pub fn clear(&self, bits: u32) {
        sched::with_irqs_off(|_| self.bits.set(self.bits.get() & !bits));
    }

    pub fn get(&self) -> u32 {
        sched::with_irqs_off(|_| self.bits.get())
    }

    /// Block until `mask` is satisfied: all its bits (`all = true`) or
    /// any of them. Returns the matching bits; `clear` consumes them.
    pub fn wait(&self, mask: u32, all: bool, clear: bool) -> u32 {
        loop {
            let hit = sched::with_irqs_off(|_| unsafe {
                match self.check(mask, all, clear) {
                    Some(got) => Some(got),
                    None => {
                        self.waiters.set(self.waiters.get() | 1 << sched::current_idx());
                        sched::block_current();
                        None
                    }
                }
            });
            if let Some(got) = hit {
                return got;
            }
        }
    }

    /// [`EventFlags::wait`] with a deadline; `None` on timeout.
    pub fn wait_timeout(&self, mask: u32, all: bool, clear: bool, ticks: u32) -> Option<u32> {
        let deadline = crate::timer::ticks().wrapping_add(ticks);
        loop {
            if let Some(got) = sched::with_irqs_off(|_| self.check(mask, all, clear)) {
                return Some(got);
            }
            if crate::timer::deadline_passed(deadline) {
                return None;
            }
            sched::sleep(1);
        }
    }

    /// Non-blocking check-and-consume. Irq-off required.
    fn check(&self, mask: u32, all: bool, clear: bool) -> Option<u32> {
        let b = self.bits.get();
        let satisfied = if all { b & mask == mask } else { b & mask != 0 };
        if !satisfied {
            return None;
        }
        if clear {
            self.bits.set(b & !mask);
        }
        Some(b & mask)
    }
}
