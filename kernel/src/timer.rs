//! System tick. The arch layer arms a periodic timer interrupt and calls
//! [`tick`] from its handler; everything time-based in the kernel hangs off
//! this counter.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Tick rate every platform's timer is programmed to.
pub const TICK_HZ: u64 = 100;

// u32 because ARMv7E-M (Cortex-M) has no 64-bit atomics; wraps after ~497
// days at 100 Hz, which the scheduler must treat as wrapping arithmetic.
static TICKS: AtomicU32 = AtomicU32::new(0);

/// Uptime heartbeat on the console — opt-in chatter for bring-up
/// debugging: `timer::set_heartbeat(true)`, or `heartbeat on` in the shell.
static HEARTBEAT: AtomicBool = AtomicBool::new(false);

pub fn set_heartbeat(on: bool) {
    HEARTBEAT.store(on, Ordering::Relaxed);
}

/// Called from the timer interrupt handler. IRQ context: keep it short.
pub fn tick() {
    let t = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    if HEARTBEAT.load(Ordering::Relaxed) && t % (5 * TICK_HZ as u32) == 0 {
        crate::kprintln!(
            "[c{} uptime {:>4} s] {} ticks",
            crate::task::current_core().0,
            t / TICK_HZ as u32,
            t
        );
    }
    crate::sched::on_tick(t);
}

pub fn ticks() -> u32 {
    TICKS.load(Ordering::Relaxed)
}

/// A drift-free periodic schedule: deadlines advance by exact intervals
/// from the previous deadline, not from "now", so jitter in the work never
/// accumulates. If the schedule falls behind by more than one interval
/// (e.g. after a long stall), it re-anchors to the present rather than
/// firing a burst of catch-up ticks.
///
/// ```ignore
/// let mut every_second = Periodic::every_ms(1000);
/// loop {
///     every_second.wait();
///     do_work(); // however long this takes, the cadence holds
/// }
/// ```
pub struct Periodic {
    next: u32,
    interval: u32,
}

impl Periodic {
    pub fn every(interval_ticks: u32) -> Self {
        Self {
            next: ticks().wrapping_add(interval_ticks),
            interval: interval_ticks.max(1),
        }
    }

    pub fn every_ms(ms: u32) -> Self {
        Self::every(((ms as u64 * TICK_HZ + 999) / 1000).max(1) as u32)
    }

    /// Sleep until the next deadline, then advance it by one interval.
    pub fn wait(&mut self) {
        crate::sched::sleep_until(self.next);
        self.next = self.next.wrapping_add(self.interval);
        // Fell behind by a full interval? Re-anchor instead of bursting.
        if self.next.wrapping_sub(ticks()) as i32 <= 0 {
            self.next = ticks().wrapping_add(self.interval);
        }
    }
}
