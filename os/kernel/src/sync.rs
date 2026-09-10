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
//! both are released, and a killed waiter's boost stays until the owner's
//! next unlock) in exchange for O(1) state.
//!
//! Waiting itself is not implemented here: every primitive parks its
//! threads in a [`WaitSet`], which owns the blocking loop, the
//! priority-ordered wake and the deadline. Timed waits (`acquire_timeout`,
//! `wait_timeout`) sit in the same ordered set as untimed ones; a timed
//! waiter of higher priority is woken first, exactly like an untimed one.

use core::cell::{Cell, UnsafeCell};
use core::ops::{Deref, DerefMut};

use crate::sched;
use crate::waitset::WaitSet;

/// The non-generic mutex core; also what `Tcb::blocked_on` points at.
pub struct RawMutex {
    /// Owning thread id + 1; 0 = free.
    owner: Cell<usize>,
    waiters: WaitSet,
}

// SAFETY: only touched inside sched::with_irqs_off critical sections.
unsafe impl Sync for RawMutex {}

impl RawMutex {
    pub const fn new() -> Self {
        Self {
            owner: Cell::new(0),
            waiters: WaitSet::new(),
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

    /// Whether the calling thread already holds this lock.
    ///
    /// For the rare caller that must not block on itself and cannot
    /// simply avoid the situation: the console, whose panic path prints
    /// and may be doing so from inside a line it is already holding.
    /// Taking the lock again there is a panic inside a panic, and a
    /// board that hangs instead of printing why.
    pub fn held_by_current(&self) -> bool {
        sched::with_irqs_off(|_| self.raw.owner_idx() == Some(sched::current_idx()))
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.raw.waiters.wait(None, |cs| unsafe {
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
                return Some(());
            }
            // Contended: inherit our priority down the owner chain, then
            // let the set park us. Unlock releases the mutex and wakes
            // the top waiter, who re-acquires via the fast path on retry:
            // no direct handoff, so `owner == me` can only ever mean
            // real reentrancy. `blocked_on` stays set until the unlocker
            // clears it, keeping transitive boost chains intact even on
            // deferred-switch arches (where the actual suspend happens
            // after this closure returns).
            let my_prio = cs.tcb_ref(me).prio;
            boost_chain(cs, self.raw.owner.get() - 1, my_prio);
            cs.tcb(me).blocked_on = &self.raw;
            None
        });
        MutexGuard { mutex: self }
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
        sched::with_irqs_off(|cs| {
            let me = sched::current_idx();
            debug_assert!(raw.owner.get() == me + 1, "unlock by non-owner");
            cs.tcb(me).held_locks -= 1;
            if cs.tcb(me).held_locks == 0 {
                let base = cs.tcb_ref(me).base_prio;
                cs.tcb(me).prio = base;
            }
            raw.owner.set(0);
            // The woken waiter outranks (or ties) every other waiter,
            // so it re-acquires before anyone it was protecting
            // against; a same-priority barger is possible and benign.
            if let Some(next) = raw.waiters.wake_one(cs) {
                cs.tcb(next).blocked_on = core::ptr::null();
            }
        });
    }
}

/// Counting semaphore. No ownership, hence no priority inheritance;
/// `release` may be called from IRQ context (the classic signal-from-ISR).
pub struct Semaphore {
    count: Cell<u32>,
    waiters: WaitSet,
}

// SAFETY: only touched inside sched::with_irqs_off critical sections.
unsafe impl Sync for Semaphore {}

impl Semaphore {
    pub const fn new(initial: u32) -> Self {
        Self {
            count: Cell::new(initial),
            waiters: WaitSet::new(),
        }
    }

    /// Take one permit if there is one. Irq-off required.
    fn take(&self) -> Option<()> {
        let c = self.count.get();
        if c > 0 {
            self.count.set(c - 1);
            Some(())
        } else {
            None
        }
    }

    /// The set this semaphore parks its waiters in, for host tests that
    /// park a thread here one step at a time.
    #[cfg(test)]
    pub(crate) fn waiters(&self) -> &WaitSet {
        &self.waiters
    }

    pub fn try_acquire(&self) -> bool {
        sched::with_irqs_off(|_| self.take()).is_some()
    }

    pub fn acquire(&self) {
        self.waiters.wait(None, |_| self.take());
    }

    /// Like [`Semaphore::acquire`], but give up after `ticks` timer
    /// ticks: bounded blocking for callers that must not wait forever
    /// (a peer that may be dead, a device that may be absent). A timed
    /// acquirer sits in the same priority-ordered set as the others;
    /// the tick readies it when the deadline passes.
    pub fn acquire_timeout(&self, ticks: u32) -> bool {
        let deadline = crate::timer::ticks().wrapping_add(ticks);
        self.waiters.wait(Some(deadline), |_| self.take()).is_some()
    }

    /// Credit one permit and wake the most urgent waiter, if any. No
    /// handoff: the woken thread takes the permit on its retry, unless
    /// a barger gets there first. ISR-safe.
    pub fn release(&self) {
        sched::with_irqs_off(|cs| {
            self.count.set(self.count.get() + 1);
            self.waiters.wake_one(cs);
        });
    }

    /// Forget all state: zero the count and wake (then forget) every
    /// waiter. For handle recyclers (the app ABI's destroy/create
    /// cycle): a recycled slot must not inherit the previous life's
    /// count or its dead owner's blocked waiters. Waiters that are
    /// still alive get one wakeup out of it; blocking on a semaphore
    /// being destroyed remains an application bug.
    pub fn reset(&self) {
        sched::with_irqs_off(|cs| {
            self.count.set(0);
            self.waiters.wake_all(cs);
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
    waiters: WaitSet,
}

// SAFETY: only touched inside sched::with_irqs_off critical sections.
unsafe impl Sync for EventFlags {}

impl EventFlags {
    pub const fn new(initial: u32) -> Self {
        Self { bits: Cell::new(initial), waiters: WaitSet::new() }
    }

    /// OR bits in and wake the waiters. Callable from IRQ context.
    pub fn set(&self, bits: u32) {
        sched::with_irqs_off(|cs| {
            self.bits.set(self.bits.get() | bits);
            self.waiters.wake_all(cs);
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
        self.waiters
            .wait(None, |_| self.check(mask, all, clear))
            .expect("an untimed wait only returns on success")
    }

    /// [`EventFlags::wait`] with a deadline; `None` on timeout.
    pub fn wait_timeout(&self, mask: u32, all: bool, clear: bool, ticks: u32) -> Option<u32> {
        let deadline = crate::timer::ticks().wrapping_add(ticks);
        self.waiters.wait(Some(deadline), |_| self.check(mask, all, clear))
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
