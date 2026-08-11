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

use crate::hook::AtomicHook;

static REGISTER: AtomicHook<fn(usize, fn())> = AtomicHook::new();

/// Install the arch's registration hook (from `BootInfo`).
pub(crate) fn set_registrar(f: fn(usize, fn())) {
    REGISTER.set(f);
}

/// Bind `handler` to interrupt line `irq` and unmask it. Handlers run in
/// interrupt context: keep them to a semaphore release or a queue push.
pub fn register(irq: usize, handler: fn()) {
    if let Some(f) = REGISTER.get() {
        f(irq, handler);
    }
}
