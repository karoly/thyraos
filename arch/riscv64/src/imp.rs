//! The real riscv64 implementation (compiled only for the riscv64 target).

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use thyra_kernel::{kprintln, timer};

global_asm!(include_str!("boot.s"));
global_asm!(include_str!("trap.s"));
global_asm!(include_str!("switch.s"));

extern "C" {
    fn _thyra_switch(save: *mut *mut u8, load: *mut u8);
    fn _thyra_thread_tramp();
}

const SCAUSE_INT: u64 = 1 << 63;
const SCAUSE_S_TIMER: u64 = SCAUSE_INT | 5;
/// Supervisor software interrupt: cause 1. This is the RISC-V
/// counterpart of an NVIC pend or a GIC software-generated interrupt,
/// and S-mode may raise it on itself, because `sip.SSIP` is writable
/// from S-mode. No PLIC is involved, so it works on any RISC-V board
/// including one whose external-interrupt controller is not up yet.
const SCAUSE_S_SOFT: u64 = SCAUSE_INT | 1;
const SIE_STIE: u64 = 1 << 5;
const SIE_SSIE: u64 = 1 << 1;
const SIP_SSIP: u64 = 1 << 1;
const SSTATUS_SIE: u64 = 1 << 1;

/// The interrupt line the software interrupt is registered under.
/// RISC-V numbers its local interrupts by `scause` code, so 1 is the
/// supervisor software interrupt and the number is not invented here.
pub const IRQ_SOFT: usize = 1;

/// Handler for the supervisor software interrupt, or 0 for none.
static SOFT_HANDLER: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// Register a handler for a local interrupt. Only [`IRQ_SOFT`] is
/// supported today: external lines need the PLIC, which is not written
/// yet, and a silent no-op for those would be worse than a refusal.
pub fn irq_register(line: usize, handler: fn()) {
    if line != IRQ_SOFT {
        thyra_kernel::kprintln!(
            "irq_register({line}): riscv64 has no PLIC driver yet; only line {IRQ_SOFT} works"
        );
        return;
    }
    SOFT_HANDLER.store(handler as usize, Ordering::Release);
    unsafe {
        asm!("csrs sie, {}", in(reg) SIE_SSIE);
    }
}

/// Raise the supervisor software interrupt on this core.
pub fn soft_irq_self() {
    unsafe {
        asm!("csrs sip, {}", in(reg) SIP_SSIP);
    }
}

/// `time` CSR increments per tick of the platform timebase; QEMU virt runs
/// it at 10 MHz. Set by `init_irqs_and_timer`, used to re-arm each tick.
static TIMER_DELTA: AtomicU64 = AtomicU64::new(0);

/// Install the trap vector, arm the SBI timer at [`timer::TICK_HZ`], and
/// enable S-mode timer interrupts.
pub fn init_irqs_and_timer(timebase_hz: u64) {
    extern "C" {
        static _trap_vector: u8;
    }
    unsafe {
        let stvec = core::ptr::addr_of!(_trap_vector) as u64;
        asm!("csrw stvec, {}", in(reg) stvec); // low bits 0 = direct mode
    }

    TIMER_DELTA.store(timebase_hz / timer::TICK_HZ, Ordering::Relaxed);
    timer_rearm();
    unsafe {
        asm!("csrs sie, {}", in(reg) SIE_STIE);
        asm!("csrs sstatus, {}", in(reg) SSTATUS_SIE);
    }
}

/// Sleep until the next interrupt.
pub fn wait_for_interrupt() {
    unsafe {
        asm!("wfi", options(nomem, nostack));
    }
}

const SSTATUS_SIE_BIT: usize = 1 << 1;

/// Mask IRQs, returning the previous sstatus.
pub fn irq_save() -> usize {
    let old: usize;
    unsafe {
        asm!("csrrci {}, sstatus, 2", out(reg) old);
    }
    old
}

pub fn irq_restore(flags: usize) {
    if flags & SSTATUS_SIE_BIT != 0 {
        unsafe {
            asm!("csrsi sstatus, 2");
        }
    }
}

/// Build the initial `_thyra_switch` frame for a fresh thread (see
/// switch.s for the layout): s0 = entry, s1 = arg, ra = trampoline.
///
/// # Safety
/// `top` must be the 16-aligned top of an exclusively-owned stack.
pub unsafe fn init_stack(top: *mut u8, entry: extern "C" fn(usize), arg: usize) -> *mut u8 {
    let frame = top.sub(208) as *mut u64;
    for i in 0..26 {
        frame.add(i).write(0);
    }
    frame.add(0).write(_thyra_thread_tramp as *const () as usize as u64); // ra
    frame.add(1).write(entry as usize as u64); // s0
    frame.add(2).write(arg as u64); // s1
    frame as *mut u8
}

/// # Safety
/// Standard context-switch contract: call with IRQs masked, valid frames.
pub unsafe fn context_switch(save: *mut *mut u8, load: *mut u8) {
    _thyra_switch(save, load);
}

fn rdtime() -> u64 {
    let t: u64;
    unsafe {
        asm!("csrr {}, time", out(reg) t);
    }
    t
}

fn timer_rearm() {
    let next = rdtime() + TIMER_DELTA.load(Ordering::Relaxed);
    // SBI TIME extension: set_timer(stime_value).
    unsafe {
        asm!(
            "ecall",
            in("a7") 0x54494D45u64, // "TIME"
            in("a6") 0u64,
            inout("a0") next => _,
            lateout("a1") _,
        );
    }
}

#[no_mangle]
extern "C" fn riscv_trap_handler() {
    let scause: u64;
    unsafe {
        asm!("csrr {}, scause", out(reg) scause);
    }
    if scause == SCAUSE_S_SOFT {
        // Clear before dispatching: the handler may raise it again,
        // and clearing afterwards would swallow that.
        unsafe {
            asm!("csrc sip, {}", in(reg) SIP_SSIP);
        }
        let h = SOFT_HANDLER.load(Ordering::Acquire);
        if h != 0 {
            // SAFETY: only ever stored from a `fn()` in `irq_register`.
            let f: fn() = unsafe { core::mem::transmute(h) };
            f();
        }
        thyra_kernel::sched::maybe_preempt();
        return;
    }
    if scause == SCAUSE_S_TIMER {
        timer_rearm();
        timer::tick();
        // Timer re-armed first, so a preempted thread's clock keeps
        // running; if this switches away, we resume right here.
        thyra_kernel::sched::maybe_preempt();
        return;
    }

    let (sepc, stval): (u64, u64);
    unsafe {
        asm!("csrr {}, sepc", out(reg) sepc);
        asm!("csrr {}, stval", out(reg) stval);
    }
    // Name the cause: every trap should say what it was, not just a code.
    const EXCEPTIONS: [&str; 16] = [
        "instruction address misaligned", "instruction access fault",
        "illegal instruction", "breakpoint", "load address misaligned",
        "load access fault", "store address misaligned", "store access fault",
        "ecall from U", "ecall from S", "reserved10", "ecall from M",
        "instruction page fault", "load page fault", "reserved14",
        "store page fault",
    ];
    const INTERRUPTS: [&str; 12] = [
        "user software", "supervisor software", "reserved2", "machine software",
        "user timer", "supervisor timer", "reserved6", "machine timer",
        "user external", "supervisor external", "reserved10", "machine external",
    ];
    let code = (scause & 0xff) as usize;
    let name = if scause & SCAUSE_INT != 0 {
        INTERRUPTS.get(code).copied().unwrap_or("unknown interrupt")
    } else {
        EXCEPTIONS.get(code).copied().unwrap_or("unknown exception")
    };
    kprintln!(
        "\nFATAL TRAP: {name} (scause {scause:#x}), sepc {sepc:#x}, stval {stval:#x}"
    );
    crate::park()
}
