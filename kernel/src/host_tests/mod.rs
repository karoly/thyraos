//! Host tests for the kernel: `cargo test -p thyra-kernel`.
//!
//! The scheduler already sits behind one seam, `sched::ArchApi`, with
//! four board adapters behind it. This module adds a fifth that runs on
//! the development machine. It never switches a stack: it reports the
//! deferred-switch model, so a reschedule only records that a switch
//! was pended and the caller keeps running. What the tests observe is
//! the scheduling decision itself (who is current, who is ready, what
//! state each slot is in), which is exactly what the arch adapters take
//! as input. The switch and everything timing-related stay fenced by
//! the on-board validation suite.
//!
//! Kernel state is process-global, so every case takes the harness
//! lock and starts from a reset table; cargo may run cases on as many
//! threads as it likes.

mod dev;
mod fake_arch;
mod irq;
mod registry;
mod sched;
mod waitset;

use crate::sched::{spawn_raw, ThreadId, MAX_THREADS};
use core::cell::UnsafeCell;
use std::sync::{Mutex, MutexGuard};

static LOCK: Mutex<()> = Mutex::new(());

/// Holds the harness lock for the life of a test case.
pub(crate) struct Harness(#[allow(dead_code)] MutexGuard<'static, ()>);

/// Serialise on the harness lock and reset the kernel to "just booted,
/// single core, idle running, spawns live".
pub(crate) fn harness() -> Harness {
    harness_with(fake_arch::API)
}

/// As [`harness`], on a chosen arch adapter.
pub(crate) fn harness_with(api: crate::sched::ArchApi) -> Harness {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    fake_arch::reset();
    crate::timer::reset();
    crate::ipc::reset();
    crate::sched::testing::reset(api);
    Harness(guard)
}

// Stacks nothing ever runs on: `spawn_raw` wants a distinct region per
// slot, and the fake `init_stack` only hands back its top.
struct Stacks(UnsafeCell<[[u8; 256]; MAX_THREADS]>);
// SAFETY: only touched under the harness lock, and only its address is used.
unsafe impl Sync for Stacks {}
static STACKS: Stacks = Stacks(UnsafeCell::new([[0; 256]; MAX_THREADS]));

extern "C" fn never_runs(_: usize) {}

/// Spawn a thread that will never execute, at `prio`, unpinned.
pub(crate) fn spawn(name: &'static str, prio: u8) -> ThreadId {
    try_spawn(name, prio).expect("spawn")
}

pub(crate) fn try_spawn(name: &'static str, prio: u8) -> Result<ThreadId, crate::sched::SpawnError> {
    // Any distinct region will do; slot choice is the scheduler's, so
    // hand every spawn the region matching the next free slot's index
    // is not possible from here. Use the name's hash to pick one.
    let idx = name.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % MAX_THREADS;
    let base = unsafe { (*STACKS.0.get())[idx].as_mut_ptr() };
    unsafe { spawn_raw(name, never_runs, 0, base, 256, prio, 0) }
}

/// One timer tick as the arch would deliver it: the counter advances,
/// sleepers are woken, and the IRQ tail runs any reschedule that asked.
pub(crate) fn tick() {
    crate::timer::tick();
    crate::sched::maybe_preempt();
}
