//! [`WaitSet`]: the threads parked on one blocking primitive, and the
//! one implementation of the blocking-loop contract they all share.
//!
//! Every primitive that can park a thread (mutex, semaphore, event
//! flags, queue, pool, byte ring, IPC channel, join) used to carry its
//! own waiter bitmask and re-implement the same loop around it: check
//! the condition inside a critical section, set my bit, mark myself
//! Blocked, schedule, leave the section, try again. Timed variants
//! did not even do that; they polled once a tick from outside the
//! ordered set. The loop now lives here once. A primitive supplies its
//! condition; the set supplies the parking, the priority-ordered wake,
//! the deadline, and the retry.
//!
//! **Contract** (unchanged, just centralised): after marking the
//! current thread Blocked and calling the scheduler, the code LEAVES
//! the critical section before retrying, because on a deferred-switch
//! arch the suspend only happens once interrupts re-enable. [`wait`]
//! is that loop; [`step`] is one pass of it, kept separate so host
//! tests can drive the contract one pass at a time.
//!
//! **Wake semantics**: no handoff. A woken thread re-runs its
//! condition and may lose to a thread that never waited (a same-
//! priority barger). `wake_one` picks the most urgent waiter, timed or
//! not; `wake_all` readies every waiter and reschedules once.
//!
//! **Deadlines**: a timed waiter is Blocked like any other, with its
//! deadline in the thread table; the tick readies it and removes its
//! bit. Its next pass gets one more look at the condition before it
//! reports the timeout, so a token that lands on the deadline tick is
//! taken, not lost.
//!
//! **Kill**: a parked thread's table entry names the set it is in, so
//! `kill` can remove the bit before recycling the slot. Wake paths
//! also skip any bit whose slot is not Blocked on this very set, so a
//! bit left behind by anything can never ready a stranger.

use core::cell::Cell;

use crate::sched::{self, Cs, MAX_THREADS};
use crate::timer;

/// One pass of the blocking loop, from inside a critical section.
pub(crate) enum Step<T> {
    /// The condition held; the wait is over.
    Done(T),
    /// The deadline passed with the condition still false.
    TimedOut,
    /// Parked. Leave the critical section, then call [`WaitSet::step`]
    /// again (on a deferred-switch arch the suspend happens in between).
    Retry,
}

/// Threads parked on one primitive, one bit per thread slot.
pub struct WaitSet(Cell<u32>);

// SAFETY: only touched inside kernel critical sections.
unsafe impl Sync for WaitSet {}

impl WaitSet {
    pub const fn new() -> Self {
        Self(Cell::new(0))
    }

    /// Block the calling thread until `cond` returns `Some`, or until
    /// `deadline` (a tick, built with `wrapping_add`) passes. `cond`
    /// runs inside the critical section and may consume the resource
    /// it found; returning `Some(v)` ends the wait with `v`. `None` is
    /// only ever returned on timeout, so an untimed wait can `unwrap`.
    pub(crate) fn wait<T>(
        &self,
        deadline: Option<u32>,
        mut cond: impl FnMut(&mut Cs) -> Option<T>,
    ) -> Option<T> {
        loop {
            match sched::with_irqs_off(|cs| self.step(cs, deadline, &mut cond)) {
                Step::Done(v) => return Some(v),
                Step::TimedOut => return None,
                // Outside the critical section on purpose: this is
                // where a deferred-switch arch actually suspends.
                Step::Retry => {}
            }
        }
    }

    /// One pass: check, else park. Condition before deadline, so a
    /// wake and a timeout that land on the same tick resolve in the
    /// waiter's favour.
    pub(crate) fn step<T>(
        &self,
        cs: &mut Cs,
        deadline: Option<u32>,
        cond: &mut impl FnMut(&mut Cs) -> Option<T>,
    ) -> Step<T> {
        let me = sched::current_idx();
        // A tick-readied timed waiter has already had its bit removed;
        // clearing again here is what makes a spurious pass harmless.
        self.remove(me);
        if let Some(v) = cond(cs) {
            return Step::Done(v);
        }
        if let Some(d) = deadline {
            if timer::deadline_passed(d) {
                return Step::TimedOut;
            }
        }
        self.0.set(self.0.get() | 1 << me);
        // SAFETY: inside the critical section the token proves.
        unsafe { sched::park_current(cs, self, deadline) };
        Step::Retry
    }

    /// Ready the most urgent waiter and reschedule. Returns its slot,
    /// so a primitive that keeps per-waiter state (the mutex's
    /// inheritance chain) can update it.
    pub(crate) fn wake_one(&self, cs: &mut Cs) -> Option<usize> {
        let next = self.most_urgent(cs)?;
        self.remove(next);
        // SAFETY: `next` is Blocked on this set (checked by `most_urgent`).
        unsafe {
            sched::ready(cs, next);
            sched::schedule_locked();
        }
        Some(next)
    }

    /// Ready every waiter and reschedule once. Returns how many.
    pub(crate) fn wake_all(&self, cs: &mut Cs) -> usize {
        let n = self.ready_all(cs);
        if n > 0 {
            // SAFETY: inside the critical section.
            unsafe { sched::schedule_locked() };
        }
        n
    }

    /// Ready every waiter WITHOUT rescheduling, for callers that will
    /// schedule themselves or must not (thread exit, kill).
    pub(crate) fn ready_all(&self, cs: &mut Cs) -> usize {
        let mask = self.0.replace(0);
        let mut n = 0;
        for i in 0..MAX_THREADS {
            if mask & (1 << i) != 0 && self.holds(cs, i) {
                // SAFETY: `i` is Blocked on this set.
                unsafe { sched::ready(cs, i) };
                n += 1;
            }
        }
        n
    }

    /// Forget `slot` (its own next pass, the tick, or `kill`).
    pub(crate) fn remove(&self, slot: usize) {
        self.0.set(self.0.get() & !(1 << slot));
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.get() == 0
    }

    /// The lowest-numbered priority among live waiters, by slot.
    /// Drops any bit whose slot is no longer Blocked on this set.
    fn most_urgent(&self, cs: &Cs) -> Option<usize> {
        let mut best = None;
        let mut best_prio = u16::MAX;
        let mut mask = self.0.get();
        for i in 0..MAX_THREADS {
            if mask & (1 << i) == 0 {
                continue;
            }
            if !self.holds(cs, i) {
                mask &= !(1 << i);
                continue;
            }
            let p = cs.tcb_ref(i).prio as u16;
            if p < best_prio {
                best_prio = p;
                best = Some(i);
            }
        }
        self.0.set(mask);
        best
    }

    /// True when `slot` really is parked here right now.
    fn holds(&self, cs: &Cs, slot: usize) -> bool {
        let t = cs.tcb_ref(slot);
        t.state == sched::State::Blocked && core::ptr::eq(t.waiting_on, self)
    }
}

impl Default for WaitSet {
    fn default() -> Self {
        Self::new()
    }
}
