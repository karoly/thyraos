//! Interrupt registration and dispatch as a kernel service, so a
//! driver binds a handler without knowing which controller routes it,
//! and so every architecture runs its handlers the same way.
//!
//! The arch owns what genuinely differs: acknowledging its controller,
//! ending the interrupt, draining a PLIC, and re-arming its timer. The
//! kernel owns the rest, once: the handler table ([`HandlerTable`]),
//! the bracket around dispatch ([`handler`]), what to do with a line
//! nobody registered (report once, mask it), and what a tick means
//! ([`tick`]).
//!
//! Line numbering is the target's own: an NVIC line, a GIC INTID, or on
//! riscv64 either `IRQ_SOFT` or `EXTERNAL_BASE + <PLIC source>`.
//!
//! Handlers run in interrupt context and must acknowledge their
//! peripheral before returning. A controller that latches its sources
//! re-enters the handler immediately if the condition is still
//! asserted.

use crate::hook::AtomicHook;
use crate::{sched, timer};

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

/// One handler slot per interrupt line, plus the dispatch policy every
/// arch used to write for itself. `label` names the line space in the
/// diagnostic ("NVIC IRQ", "INTID", "PLIC source").
pub struct HandlerTable<const N: usize> {
    slots: [AtomicHook<fn()>; N],
    label: &'static str,
}

impl<const N: usize> HandlerTable<N> {
    pub const fn new(label: &'static str) -> Self {
        Self { slots: [const { AtomicHook::new() }; N], label }
    }

    /// Bind `line`; false when it is outside the table.
    pub fn set(&self, line: usize, handler: fn()) -> bool {
        match self.slots.get(line) {
            Some(slot) => {
                slot.set(handler);
                true
            }
            None => false,
        }
    }

    pub fn get(&self, line: usize) -> Option<fn()> {
        self.slots.get(line).and_then(|h| h.get())
    }

    /// Run `line`'s handler. With no owner, report it and hand the line
    /// to `mask`: returning would re-enter forever while the peripheral
    /// still asserts, and one diagnostic beats a livelock. Returns
    /// whether an owner ran.
    pub fn dispatch(&self, line: usize, mask: impl FnOnce(usize)) -> bool {
        match self.get(line) {
            Some(f) => {
                f();
                true
            }
            None => {
                crate::kprintln!("\nspurious {} {line} with no handler; masking it", self.label);
                mask(line);
                false
            }
        }
    }
}

/// The interrupt-handler bracket. Marks handler context around `body`
/// (so a wake requested inside it is deferred rather than switching
/// mid-handler, and a fault inside it is recognised as such), then runs
/// the one intended reschedule at the tail, after `body` has ended the
/// interrupt. Every arch's interrupt entry is `handler(|| ...)`.
pub fn handler(body: impl FnOnce()) {
    sched::enter_irq();
    body();
    // Leave handler context BEFORE the intended switch point, so the
    // one reschedule at the IRQ tail is not itself deferred.
    sched::exit_irq();
    sched::maybe_preempt();
}

/// The arch's tick timer, as the kernel drives it: a one-shot timer
/// supplies the re-arm for the next period, a free-running periodic
/// one (SysTick) supplies a no-op.
pub struct TickSource {
    pub rearm: fn(),
}

/// The tick interrupt, from inside [`handler`]. Re-arms first, so a
/// thread preempted by this tick keeps a running clock, then advances
/// the kernel's one clock from core 0 only: on an SMP part every core
/// takes its own timer interrupt (and reschedules at the tail), but
/// time moves once.
pub fn tick(src: &TickSource) {
    (src.rearm)();
    if sched::core_id() == 0 {
        timer::tick();
    }
}
