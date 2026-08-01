//! Interrupt registration as a kernel service, so drivers can bind
//! handlers without knowing the interrupt controller (NVIC today; GIC and
//! PLIC route through the same call once dynamic registration lands on
//! the A-class/RISC-V ports).

use core::sync::atomic::{AtomicUsize, Ordering};

static REGISTER: AtomicUsize = AtomicUsize::new(0);

/// Install the arch's registration hook (from `BootInfo`).
pub(crate) fn set_registrar(f: fn(usize, fn())) {
    REGISTER.store(f as usize, Ordering::Release);
}

/// Bind `handler` to interrupt line `irq` and unmask it. Handlers run in
/// interrupt context: keep them to a semaphore release or a queue push.
pub fn register(irq: usize, handler: fn()) {
    let raw = REGISTER.load(Ordering::Acquire);
    if raw != 0 {
        // SAFETY: stored from a valid fn in `set_registrar`.
        let f: fn(usize, fn()) = unsafe { core::mem::transmute(raw) };
        f(irq, handler);
    }
}
