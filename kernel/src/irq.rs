//! Interrupt registration as a kernel service, so a driver binds a
//! handler without knowing which controller routes it. The NVIC, GICv2,
//! GICv3 and the RISC-V PLIC all arrive through this call; the arch
//! supplies the registrar via `BootInfo::irq_register`.
//!
//! Line numbering is the target's own: an NVIC line, a GIC INTID, or on
//! riscv64 either `IRQ_SOFT` or `EXTERNAL_BASE + <PLIC source>`.
//!
//! Handlers run in interrupt context and must acknowledge their
//! peripheral before returning. A controller that latches its sources
//! re-enters the handler immediately if the condition is still
//! asserted.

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
