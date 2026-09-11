//! Software timers: one-shot and periodic *callbacks*, complementing
//! [`crate::timer::Periodic`] (which blocks a task on its own cadence).
//! "Call this in 200 ms unless cancelled" lives here.
//!
//! Callbacks run in a dedicated per-image service task (never in
//! interrupt context), so they may print, take mutexes, and signal:
//! keep them short anyway, they share one thread. Periodic deadlines
//! advance by their period (drift-free, same policy as `Periodic`).
//!
//! Resolution today is the scheduler tick: the service polls the table
//! at tick granularity. The planned upgrade is a platform backend that
//! arms a hardware comparator (TIM compare on the H7, `CNTP_CVAL` on
//! A-class, `mtimecmp` on RISC-V) for the nearest deadline: that is
//! also the door to tickless idle, and it changes only this module's
//! waiting strategy, not its API.

use core::cell::UnsafeCell;

use crate::task::{ClusterId, CoreId, Task};
use crate::{sched, timer};

const MAX: usize = 8;

#[derive(Clone, Copy)]
struct Slot {
    cb: fn(),
    deadline: u32,
    /// 0 = one-shot (slot frees after firing).
    period: u32,
}

struct Table(UnsafeCell<[Option<Slot>; MAX]>);

// SAFETY: only touched inside sched::with_irqs_off critical sections.
unsafe impl Sync for Table {}

static TIMERS: Table = Table(UnsafeCell::new([None; MAX]));

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TimerId(usize);

fn arm(first_after: u32, period: u32, cb: fn()) -> Option<TimerId> {
    sched::with_irqs_off(|_| unsafe {
        let slots = &mut *TIMERS.0.get();
        let slot = slots.iter_mut().enumerate().find(|(_, s)| s.is_none())?;
        *slot.1 = Some(Slot {
            cb,
            deadline: timer::ticks().wrapping_add(first_after),
            period,
        });
        Some(TimerId(slot.0))
    })
}

/// Run `cb` once, `ticks` from now. `None` when all timer slots are
/// armed.
pub fn after(ticks: u32, cb: fn()) -> Option<TimerId> {
    arm(ticks, 0, cb)
}

/// Run `cb` every `period` ticks (first fire one period from now).
pub fn every(period: u32, cb: fn()) -> Option<TimerId> {
    arm(period.max(1), period.max(1), cb)
}

/// Cancel; false when the timer already fired (one-shot) or the id was
/// never armed.
pub fn cancel(id: TimerId) -> bool {
    sched::with_irqs_off(|_| unsafe {
        let slots = &mut *TIMERS.0.get();
        slots.get_mut(id.0).map(|s| s.take().is_some()).unwrap_or(false)
    })
}

fn service_main(_: usize) {
    loop {
        // Pop ONE due callback per critical section and run it outside,
        // so callbacks never execute with interrupts masked.
        let due = sched::with_irqs_off(|_| unsafe {
            let now = timer::ticks();
            let slots = &mut *TIMERS.0.get();
            for s in slots.iter_mut() {
                if let Some(slot) = s {
                    if timer::reached(now, slot.deadline) {
                        let cb = slot.cb;
                        if slot.period > 0 {
                            slot.deadline = slot.deadline.wrapping_add(slot.period);
                        } else {
                            *s = None;
                        }
                        return Some(cb);
                    }
                }
            }
            None
        });
        match due {
            Some(cb) => cb(),
            None => sched::sleep(1),
        }
    }
}

// Every kernel image runs its own timer service (AMP peers included).
//
// The stack is the callbacks', not the service's: its own loop is
// shallow, and what runs on it is whatever a timer was armed with. The
// `tiny` figure is therefore a real constraint on such a board rather
// than a saving, and it is the first thing to raise if a callback
// there overflows.
#[cfg(not(feature = "tiny"))]
static SERVICE: Task<4096> = Task::new();
#[cfg(feature = "tiny")]
static SERVICE: Task<1024> = Task::new();

fn spawn_hook(_core: CoreId, _cluster: ClusterId) {
    SERVICE
        .spawn_arg("swtimer", 1, service_main, 0)
        .expect("spawn swtimer");
}

#[cfg_attr(not(target_os = "macos"), link_section = ".thyra_tasks")]
#[cfg_attr(target_os = "macos", link_section = "__DATA,thyra_tasks")]
#[used]
static REGISTRATION: fn(CoreId, ClusterId) = spawn_hook;
