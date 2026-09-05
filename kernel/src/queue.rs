//! MPMC queue: any number of tasks may send and receive, blocking on
//! full or empty. This is the convenience complement to
//! [`crate::ipc::Channel`], which stays strictly SPSC because that is
//! what makes it lock-free across AMP cores; a `Queue` lives within
//! one kernel.
//!
//! The critical-section primitive underneath (`sched::with_irqs_off`)
//! IS the pluggable lock seam: on today's unicore images a brief IRQ
//! mask is the optimal implementation, and the SMP milestone replaces
//! that one primitive with a spinlock without touching queue logic.

use core::cell::{Cell, UnsafeCell};
use core::mem::MaybeUninit;

use crate::sched;
use crate::waitset::WaitSet;

pub struct Queue<T, const N: usize> {
    slots: UnsafeCell<[MaybeUninit<T>; N]>,
    /// Index of the oldest element and current length.
    head: Cell<usize>,
    len: Cell<usize>,
    send_waiters: WaitSet,
    recv_waiters: WaitSet,
}

// SAFETY: all state is touched inside sched::with_irqs_off sections.
unsafe impl<T: Send, const N: usize> Sync for Queue<T, N> {}

impl<T, const N: usize> Queue<T, N> {
    pub const fn new() -> Self {
        assert!(N > 0 && N <= 32);
        Self {
            slots: UnsafeCell::new([const { MaybeUninit::uninit() }; N]),
            head: Cell::new(0),
            len: Cell::new(0),
            send_waiters: WaitSet::new(),
            recv_waiters: WaitSet::new(),
        }
    }

    /// Non-blocking send; gives the value back when full. ISR-safe.
    pub fn try_send(&self, v: T) -> Result<(), T> {
        sched::with_irqs_off(|cs| unsafe {
            if self.len.get() == N {
                return Err(v);
            }
            self.push_locked(cs, v);
            Ok(())
        })
    }

    /// Send, blocking while the queue is full.
    pub fn send(&self, v: T) {
        let mut v = Some(v);
        self.send_waiters.wait(None, |cs| unsafe {
            if self.len.get() < N {
                self.push_locked(cs, v.take().expect("sent once"));
                Some(())
            } else {
                None
            }
        });
    }

    /// Non-blocking receive. ISR-safe.
    pub fn try_recv(&self) -> Option<T> {
        sched::with_irqs_off(|cs| unsafe {
            if self.len.get() == 0 {
                return None;
            }
            Some(self.pop_locked(cs))
        })
    }

    /// Receive, blocking while empty.
    pub fn recv(&self) -> T {
        self.recv_waiters
            .wait(None, |cs| unsafe { self.pop_if_any(cs) })
            .expect("an untimed wait only returns on success")
    }

    /// [`Queue::recv`] with a deadline; `None` on timeout.
    pub fn recv_timeout(&self, ticks: u32) -> Option<T> {
        let deadline = crate::timer::ticks().wrapping_add(ticks);
        self.recv_waiters.wait(Some(deadline), |cs| unsafe { self.pop_if_any(cs) })
    }

    /// Irq-off required.
    unsafe fn pop_if_any(&self, cs: &mut sched::Cs) -> Option<T> {
        (self.len.get() > 0).then(|| self.pop_locked(cs))
    }

    pub fn len(&self) -> usize {
        sched::with_irqs_off(|_| self.len.get())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Irq-off required, space checked by the caller.
    unsafe fn push_locked(&self, cs: &mut sched::Cs, v: T) {
        let idx = (self.head.get() + self.len.get()) % N;
        (*self.slots.get())[idx].write(v);
        self.len.set(self.len.get() + 1);
        self.recv_waiters.wake_one(cs);
    }

    /// Irq-off required, non-emptiness checked by the caller.
    unsafe fn pop_locked(&self, cs: &mut sched::Cs) -> T {
        let idx = self.head.get();
        let v = (*self.slots.get())[idx].assume_init_read();
        self.head.set((idx + 1) % N);
        self.len.set(self.len.get() - 1);
        self.send_waiters.wake_one(cs);
        v
    }
}
