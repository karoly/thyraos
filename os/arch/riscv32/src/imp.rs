//! The real riscv32 implementation (compiled only for the riscv32 target).

use core::arch::{asm, global_asm};
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicUsize, Ordering};

use thyra_kernel::hook::AtomicHook;
use thyra_kernel::{kprintln, timer};

global_asm!(include_str!("boot.s"));
global_asm!(include_str!("trap.s"));
global_asm!(include_str!("switch.s"));

extern "C" {
    fn _thyra_switch(save: *mut *mut u8, load: *mut u8);
    fn _thyra_thread_tramp();
}

const CAUSE_INT: usize = 1 << 31;
const CAUSE_SOFT: usize = CAUSE_INT | 3;
const CAUSE_TIMER: usize = CAUSE_INT | 7;
const CAUSE_EXT: usize = CAUSE_INT | 11;
const IE_SOFT: usize = 1 << 3;
const IE_TIMER: usize = 1 << 7;
const IE_EXT: usize = 1 << 11;
/// mstatus.MIE
const STATUS_IE: usize = 1 << 3;

// ---- the CLINT -------------------------------------------------------------
//
// Machine mode has no firmware beneath it, so `mip.MSIP` and `mip.MTIP`
// are read-only here and both are driven by the CLINT's memory-mapped
// words, exactly as on the K210. The difference is width: on RV32 the
// 64-bit mtime and mtimecmp are two words each, and the two halves can
// be caught on either side of a carry.

static CLINT: AtomicUsize = AtomicUsize::new(0);
const MSIP: usize = 0x0;
const MTIMECMP: usize = 0x4000;
const MTIME: usize = 0xBFF8;

fn clint() -> usize {
    CLINT.load(Ordering::Acquire)
}

fn clint_word(off: usize) -> *mut u32 {
    (clint() + off) as *mut u32
}

/// mtime, read high-low-high so a carry out of the low word between
/// the two reads cannot produce a time off by 2^32.
fn now() -> u64 {
    if clint() == 0 {
        return 0;
    }
    unsafe {
        loop {
            let hi = read_volatile(clint_word(MTIME + 4));
            let lo = read_volatile(clint_word(MTIME));
            if read_volatile(clint_word(MTIME + 4)) == hi {
                return ((hi as u64) << 32) | lo as u64;
            }
        }
    }
}

/// Set mtimecmp without a spurious interrupt in between: park the high
/// word at its maximum first, so the half-written value is never in
/// the past, then write low and the real high. Writing it above mtime
/// is also the acknowledge: MTIP is level.
fn timer_set(next: u64) {
    if clint() == 0 {
        return;
    }
    unsafe {
        write_volatile(clint_word(MTIMECMP + 4), u32::MAX);
        write_volatile(clint_word(MTIMECMP), next as u32);
        write_volatile(clint_word(MTIMECMP + 4), (next >> 32) as u32);
    }
}

fn soft_set(v: u32) {
    if clint() != 0 {
        unsafe { write_volatile(clint_word(MSIP), v) }
    }
}

// ---- the external-interrupt controller --------------------------------------
//
// A LiteX VexRiscv has no PLIC. Its peripherals' interrupt lines come
// straight into the core as one 32-bit vector, gated by a mask CSR and
// readable through a pending CSR, both custom machine-level CSRs that
// LiteX's own `irq.h` names CSR_IRQ_MASK (0xBC0) and CSR_IRQ_PENDING
// (0xFC0). Any unmasked pending line raises the machine external
// interrupt. The lines are level, so the peripheral's own event
// register is the acknowledge; that is the handler's job.

/// Interrupt lines the controller carries: one per mask bit.
pub const MAX_SOURCES: usize = 32;

fn irq_mask() -> usize {
    let v: usize;
    unsafe { asm!("csrr {}, 0xBC0", out(reg) v) };
    v
}

fn set_irq_mask(v: usize) {
    unsafe { asm!("csrw 0xBC0, {}", in(reg) v) }
}

fn irq_pending() -> usize {
    let v: usize;
    unsafe { asm!("csrr {}, 0xFC0", out(reg) v) };
    v
}

static EXT_HANDLERS: thyra_kernel::irq::HandlerTable<MAX_SOURCES> =
    thyra_kernel::irq::HandlerTable::new("LiteX interrupt line");

static TICK: thyra_kernel::irq::TickSource = thyra_kernel::irq::TickSource { rearm: timer_rearm };

fn ie_enable(bits: usize) {
    unsafe { asm!("csrs mie, {}", in(reg) bits) }
}

/// The interrupt line the software interrupt is registered under: its
/// machine-mode cause code, so the number is not invented here.
pub const IRQ_SOFT: usize = CAUSE_SOFT & 0xff;

/// External lines start at 0 and would collide with the local cause
/// numbers, so `irq_register` takes them as `EXTERNAL_BASE + line`,
/// keeping one flat line space for `kernel::irq` as every other arch
/// has (and the same base the riscv64 crate uses for PLIC sources).
pub const EXTERNAL_BASE: usize = 0x1000;

/// Handler for the machine software interrupt, if any.
static SOFT_HANDLER: AtomicHook<fn()> = AtomicHook::new();

/// Register a handler for [`IRQ_SOFT`] or for `EXTERNAL_BASE + line`,
/// which also unmasks that line. Anything else is refused out loud.
pub fn irq_register(line: usize, handler: fn()) {
    if line == IRQ_SOFT {
        SOFT_HANDLER.set(handler);
        ie_enable(IE_SOFT);
        return;
    }
    if line < EXTERNAL_BASE || line - EXTERNAL_BASE >= MAX_SOURCES {
        kprintln!(
            "irq_register({line}): not a line here; use IRQ_SOFT, or \
             EXTERNAL_BASE + <LiteX interrupt 0..{MAX_SOURCES}>"
        );
        return;
    }
    let src = line - EXTERNAL_BASE;
    EXT_HANDLERS.set(src, handler);
    set_irq_mask(irq_mask() | 1 << src);
    ie_enable(IE_EXT);
}

/// What is currently registered for `line`, if anything (the suite
/// borrows the console's line to time a real external interrupt).
pub fn irq_handler(line: usize) -> Option<fn()> {
    if line == IRQ_SOFT {
        SOFT_HANDLER.get()
    } else if line >= EXTERNAL_BASE {
        EXT_HANDLERS.get(line - EXTERNAL_BASE)
    } else {
        None
    }
}

/// Raise the software interrupt on this core.
pub fn soft_irq_self() {
    soft_set(1);
}

/// mtime ticks per kernel tick, set by `init_irqs_and_timer`. A u32's
/// worth is plenty (50 MHz / 100 Hz is 500 000), and RV32 has no
/// 64-bit atomics to hold more.
static TIMER_DELTA: AtomicUsize = AtomicUsize::new(0);

/// Ticks of the CLINT's mtime since reset.
pub fn timebase_now() -> u64 {
    now()
}

/// Adopt the CLINT. It is both the timer and the software interrupt, so
/// this must run before [`init_irqs_and_timer`] and before anything
/// raises [`IRQ_SOFT`].
pub fn init_clint(base: usize) {
    CLINT.store(base, Ordering::Release);
}

/// Install the trap vector, arm the tick timer at [`timer::TICK_HZ`],
/// and enable timer interrupts. [`init_clint`] must already have run.
pub fn init_irqs_and_timer(timebase_hz: u64) {
    extern "C" {
        static _trap_vector: u8;
    }
    // Direct mode: the vector's low two bits are zero (trap.s aligns it).
    unsafe { asm!("csrw mtvec, {}", in(reg) core::ptr::addr_of!(_trap_vector)) };

    if clint() == 0 {
        kprintln!(
            "init_irqs_and_timer: no CLINT adopted; call init_clint first. \
             Without it there is no timer and no software interrupt."
        );
        return;
    }
    TIMER_DELTA.store((timebase_hz / timer::TICK_HZ) as usize, Ordering::Relaxed);
    timer_rearm();
    ie_enable(IE_TIMER);
    irq_unmask();
}

/// Sleep until the next interrupt.
pub fn wait_for_interrupt() {
    unsafe { asm!("wfi", options(nomem, nostack)) }
}

/// Mask IRQs, returning the previous mstatus.
pub fn irq_save() -> usize {
    let old: usize;
    unsafe { asm!("csrrci {}, mstatus, 8", out(reg) old) };
    old
}

pub fn irq_restore(flags: usize) {
    if flags & STATUS_IE != 0 {
        irq_unmask();
    }
}

/// Unmask interrupts (the trampoline's post-handover enable).
pub fn irq_unmask() {
    unsafe { asm!("csrsi mstatus, 8") }
}

/// Build the initial `_thyra_switch` frame for a fresh thread (see
/// switch.s for the layout): s0 = entry, s1 = arg, ra = trampoline.
///
/// # Safety
/// `top` must be the 16-aligned top of an exclusively-owned stack.
pub unsafe fn init_stack(top: *mut u8, entry: extern "C" fn(usize), arg: usize) -> *mut u8 {
    let frame = top.sub(64) as *mut usize;
    for i in 0..16 {
        frame.add(i).write(0);
    }
    frame.add(0).write(_thyra_thread_tramp as *const () as usize); // ra
    frame.add(1).write(entry as usize); // s0
    frame.add(2).write(arg); // s1
    frame as *mut u8
}

/// # Safety
/// Standard context-switch contract: call with IRQs masked, valid frames.
pub unsafe fn context_switch(save: *mut *mut u8, load: *mut u8) {
    _thyra_switch(save, load);
}

fn timer_rearm() {
    timer_set(now() + TIMER_DELTA.load(Ordering::Relaxed) as u64);
}

#[no_mangle]
extern "C" fn riscv_trap_handler() {
    let cause: usize;
    unsafe { asm!("csrr {}, mcause", out(reg) cause) };
    if cause == CAUSE_SOFT {
        // Clear before dispatching: the handler may raise it again,
        // and clearing afterwards would swallow that.
        soft_set(0);
        thyra_kernel::irq::handler(|| {
            if let Some(f) = SOFT_HANDLER.get() {
                f();
            }
        });
        return;
    }
    if cause == CAUSE_EXT {
        thyra_kernel::irq::handler(|| {
            // Every unmasked line that is pending now. A line whose
            // handler does not acknowledge its peripheral fires again
            // the moment this returns, so a line with no handler at all
            // is masked by the table's fallback rather than left to
            // wedge the core.
            let mut live = irq_pending() & irq_mask();
            while live != 0 {
                let src = live.trailing_zeros() as usize;
                live &= live - 1;
                EXT_HANDLERS.dispatch(src, |s| set_irq_mask(irq_mask() & !(1 << s)));
            }
        });
        return;
    }
    if cause == CAUSE_TIMER {
        // Re-armed first by the kernel's tick, so a preempted thread's
        // clock keeps running; if this switches away, we resume here.
        thyra_kernel::irq::handler(|| thyra_kernel::irq::tick(&TICK));
        return;
    }

    let (epc, tval): (usize, usize);
    unsafe {
        asm!("csrr {}, mepc", out(reg) epc);
        asm!("csrr {}, mtval", out(reg) tval);
    }
    // Name the cause: every trap should say what it was, not just a code.
    const EXCEPTIONS: [&str; 12] = [
        "instruction address misaligned", "instruction access fault",
        "illegal instruction", "breakpoint", "load address misaligned",
        "load access fault", "store address misaligned", "store access fault",
        "ecall from U", "ecall from S", "reserved10", "ecall from M",
    ];
    let code = cause & 0xff;
    let name = if cause & CAUSE_INT != 0 {
        "unexpected interrupt"
    } else {
        EXCEPTIONS.get(code).copied().unwrap_or("unknown exception")
    };
    kprintln!("\nFATAL TRAP: {name} (cause {cause:#x}), epc {epc:#x}, tval {tval:#x}");
    crate::park()
}
