//! EXTI: GPIO edge interrupts routed to task-facing handlers.
//!
//! `attach` muxes the pin's port onto its EXTI line (SYSCFG), configures
//! the edge, unmasks the CPU1 interrupt, and binds the shared NVIC vector
//! through `kernel::irq`. Handlers typically release a `Semaphore` so a
//! task can wait on the edge without polling.
//!
//! Lines 0 and 1 are reserved: the AMP platforms use them as cross-core
//! doorbells. `attach` asserts on them.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicUsize, Ordering};

use super::gpio::Pin;
use super::rcc;

const EXTI: usize = 0x5800_0000;
const RTSR1: usize = EXTI + 0x00;
const FTSR1: usize = EXTI + 0x04;
const C1IMR1: usize = EXTI + 0x80;
const C1PR1: usize = EXTI + 0x88;

const SYSCFG_EXTICR: usize = 0x5800_0400 + 0x08; // EXTICR1..4

/// One semaphore per EXTI line, so drivers can offer "wait for edge"
/// without each consumer wiring its own ISR plumbing.
static LINE_SEMS: [thyra_kernel::sync::Semaphore; 16] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const S: thyra_kernel::sync::Semaphore = thyra_kernel::sync::Semaphore::new(0);
    [S; 16]
};

/// The semaphore released on each configured edge of `line` (used by
/// [`attach_semaphore`]; also available for custom waiting schemes).
pub fn line_semaphore(line: u8) -> &'static thyra_kernel::sync::Semaphore {
    &LINE_SEMS[line as usize]
}

/// Like [`attach`], but edges release the line's semaphore instead of
/// calling a handler: the "task blocks on an edge" pattern in one call.
pub fn attach_semaphore(pin: &Pin, edge: Edge) {
    // Per-line trampolines: a fn() per line, so `attach` stays simple.
    macro_rules! releasers {
        ($($n:literal),*) => { [ $( { fn r() { LINE_SEMS[$n].release(); } r as fn() } ),* ] };
    }
    static RELEASERS: [fn(); 16] =
        releasers!(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
    attach(pin, edge, RELEASERS[pin.line() as usize]);
}

#[derive(Clone, Copy)]
pub enum Edge {
    Rising,
    Falling,
    Both,
}

static HANDLERS: [AtomicUsize; 16] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const Z: AtomicUsize = AtomicUsize::new(0);
    [Z; 16]
};

fn nvic_irq_for(line: usize) -> usize {
    match line {
        0..=4 => 6 + line, // EXTI0..EXTI4
        5..=9 => 23,       // EXTI9_5
        _ => 40,           // EXTI15_10
    }
}

fn dispatch() {
    let pending = unsafe { read_volatile(C1PR1 as *const u32) } & 0xFFFC; // lines 2..15
    if pending != 0 {
        unsafe { write_volatile(C1PR1 as *mut u32, pending) }; // ack (W1C)
        for line in 2..16 {
            if pending & (1 << line) != 0 {
                let raw = HANDLERS[line].load(Ordering::Acquire);
                if raw != 0 {
                    // SAFETY: stored from a valid `fn()` in `attach`.
                    let f: fn() = unsafe { core::mem::transmute(raw) };
                    f();
                }
            }
        }
    }
}

/// Route `pin`'s edge to `handler` (interrupt context, so keep it to a
/// semaphore release or similar). One handler per EXTI line.
pub fn attach(pin: &Pin, edge: Edge, handler: fn()) {
    let line = pin.line() as usize;
    assert!(line >= 2, "EXTI lines 0/1 are the cross-core doorbells");

    rcc::enable(rcc::APB4ENR, 1); // SYSCFGEN
    unsafe {
        // SYSCFG EXTICRx: which port drives this line.
        let reg = (SYSCFG_EXTICR + 4 * (line / 4)) as *mut u32;
        let shift = ((line % 4) as u32) * 4;
        write_volatile(
            reg,
            read_volatile(reg) & !(0xF << shift) | ((pin.port_index() as u32) << shift),
        );

        let set = |addr: usize| {
            write_volatile(addr as *mut u32, read_volatile(addr as *const u32) | (1 << line))
        };
        match edge {
            Edge::Rising => set(RTSR1),
            Edge::Falling => set(FTSR1),
            Edge::Both => {
                set(RTSR1);
                set(FTSR1);
            }
        }
        HANDLERS[line].store(handler as usize, Ordering::Release);
        set(C1IMR1);
    }
    thyra_kernel::irq::register(nvic_irq_for(line), dispatch);
}
