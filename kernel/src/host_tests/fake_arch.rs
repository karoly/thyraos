//! The host adapter for `sched::ArchApi`.
//!
//! Deferred switching with no exception behind it: `context_switch`
//! counts how many times the scheduler asked for a swap and returns.
//! Interrupts cannot be masked on the host and never fire, so
//! `irq_save` reports "already masked" and the restore is a no-op;
//! with one core the kernel takes no lock, so this is sound.

use crate::sched::{ArchApi, Entry};
use core::sync::atomic::{AtomicUsize, Ordering};

static SWITCHES: AtomicUsize = AtomicUsize::new(0);

/// How many context switches the scheduler has pended since `reset`.
pub(crate) fn switches() -> usize {
    SWITCHES.load(Ordering::Relaxed)
}

pub(crate) fn reset() {
    SWITCHES.store(0, Ordering::Relaxed);
}

fn irq_save() -> usize {
    0
}
fn irq_restore(_flags: usize) {}
fn irq_unmask() {}
fn core_id() -> usize {
    0
}
unsafe fn init_stack(top: *mut u8, _entry: Entry, _arg: usize) -> *mut u8 {
    top
}
unsafe fn context_switch(_save: *mut *mut u8, _load: *mut u8) {
    SWITCHES.fetch_add(1, Ordering::Relaxed);
}
fn protect_stack(_slot: usize, _base: *mut u8, _len: usize) -> usize {
    0
}
fn unprotect_stack(_slot: usize) {}
fn unprotect_range(_addr: usize, _len: usize) {}

pub(crate) const API: ArchApi = ArchApi {
    irq_save,
    irq_restore,
    init_stack,
    context_switch,
    deferred_switch: true,
    core_id,
    irq_unmask,
    protect_stack,
    unprotect_stack,
    unprotect_range,
};

/// The same adapter reporting the direct-switch model, for the rules
/// that only apply there (a wake inside an ISR must not switch until
/// the handler tail). The switch itself is still a recorded no-op.
pub(crate) const API_DIRECT: ArchApi = ArchApi { deferred_switch: false, ..API };
