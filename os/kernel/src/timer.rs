//! System tick. The arch layer arms a periodic timer interrupt and calls
//! [`tick`] from its handler; everything time-based in the kernel hangs off
//! this counter.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Tick rate every platform's timer is programmed to.
pub const TICK_HZ: u64 = 100;

// u32 because ARMv7E-M (Cortex-M) has no 64-bit atomics; wraps after ~497
// days at 100 Hz, which the scheduler must treat as wrapping arithmetic.
static TICKS: AtomicU32 = AtomicU32::new(0);

/// Uptime heartbeat on the console: opt-in chatter for bring-up
/// debugging: `timer::set_heartbeat(true)`, or `heartbeat on` in the shell.
static HEARTBEAT: AtomicBool = AtomicBool::new(false);

pub fn set_heartbeat(on: bool) {
    HEARTBEAT.store(on, Ordering::Relaxed);
}

/// Called from the timer interrupt handler. IRQ context: keep it short.
pub fn tick() {
    let t = crate::rmw::add_u32(&TICKS, 1, Ordering::Relaxed) + 1;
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

/// Host tests start every case from tick zero.
#[cfg(test)]
pub(crate) fn reset() {
    TICKS.store(0, Ordering::Relaxed);
}

/// True once counter value `now` has reached or passed `deadline`,
/// correct across the u32 wrap (deadlines are built with `wrapping_add`).
/// Clock-agnostic: `now`/`deadline` may be ticks or any monotonic u32.
///
/// This is the one home for the `wrapping_sub(..) as i32 >= 0` idiom,
/// which silently inverts (waits ~497 days instead of firing) if written
/// backwards. Prefer [`deadline_passed`] when `now` is the current tick.
#[inline]
pub fn reached(now: u32, deadline: u32) -> bool {
    now.wrapping_sub(deadline) as i32 >= 0
}

/// True once the current tick has reached or passed `deadline`.
#[inline]
pub fn deadline_passed(deadline: u32) -> bool {
    reached(ticks(), deadline)
}

/// Measure a free-running cycle counter's rate against an independent
/// reference clock, by spinning a 20 ms window.
///
/// `ref_now` reads a monotonic counter ticking at `ref_hz`; `cycles`
/// reads the counter whose rate we want. Both may wrap (the arithmetic
/// is wrap-safe). Returns 0 when the reference is unusable (`ref_hz == 0`
/// or no elapsed reference time), so a caller can report "unmeasured"
/// instead of dividing by zero.
///
/// Each arch that has a cycle counter and a reference clock reduces to
/// this one call: the register reads differ (CNTPCT/PMCCNTR on ARM,
/// mtime/rdcycle on RISC-V), the window math does not. Callers keep any
/// pre-checks their reference needs (e.g. detecting an absent CLINT that
/// would never advance) around this call.
pub fn measure_cycle_hz(ref_hz: u32, ref_now: impl Fn() -> u64, cycles: impl Fn() -> u64) -> u32 {
    if ref_hz == 0 {
        return 0;
    }
    let window = (ref_hz / 50) as u64; // 20 ms, long enough to be stable
    let t0 = ref_now();
    let c0 = cycles();
    while ref_now().wrapping_sub(t0) < window {}
    let dt = ref_now().wrapping_sub(t0);
    let elapsed = cycles().wrapping_sub(c0);
    if dt == 0 {
        return 0;
    }
    ((elapsed * ref_hz as u64) / dt) as u32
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
