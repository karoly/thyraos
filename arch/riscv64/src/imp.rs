//! The real riscv64 implementation (compiled only for the riscv64 target).

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use thyra_kernel::{kprintln, timer};

// MMODE selects which privilege level's CSRs the assembly uses. The
// K210 implements machine and user modes only, so it assembles the
// m-variant and runs with no SBI beneath it; every other RISC-V target
// here is entered in S-mode by OpenSBI.
#[cfg(feature = "m-mode")]
global_asm!(".set MMODE, 1", include_str!("boot.s"));
#[cfg(not(feature = "m-mode"))]
global_asm!(".set MMODE, 0", include_str!("boot.s"));
#[cfg(feature = "m-mode")]
global_asm!(".set MMODE, 1", include_str!("trap.s"));
#[cfg(not(feature = "m-mode"))]
global_asm!(".set MMODE, 0", include_str!("trap.s"));
#[cfg(feature = "m-mode")]
global_asm!(".set MMODE, 1", include_str!("switch.s"));
#[cfg(not(feature = "m-mode"))]
global_asm!(".set MMODE, 0", include_str!("switch.s"));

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

/// Supervisor external interrupt: cause 9, the one the PLIC raises.
const SCAUSE_S_EXT: u64 = SCAUSE_INT | 9;
const SIE_SEIE: u64 = 1 << 9;

/// The interrupt line the software interrupt is registered under.
/// RISC-V numbers its local interrupts by `scause` code, so 1 is the
/// supervisor software interrupt and the number is not invented here.
pub const IRQ_SOFT: usize = 1;

/// External interrupt lines are PLIC source numbers, which start at 1
/// and collide with the local cause numbers. `register` therefore
/// takes an external source as `EXTERNAL_BASE + source`, keeping one
/// flat line space for `kernel::irq` as every other arch has.
pub const EXTERNAL_BASE: usize = 0x1000;

/// Highest PLIC source this table holds. The SG2000 declares 101
/// sources (`riscv,ndev = 0x65`) and QEMU virt declares 53, so 128
/// covers both with room to spare.
const MAX_SOURCES: usize = 128;

static EXT_HANDLERS: [core::sync::atomic::AtomicUsize; MAX_SOURCES] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; MAX_SOURCES];

/// The PLIC and the context this hart uses, once a board declares one.
static PLIC_BASE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static PLIC_CONTEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Adopt a PLIC. `context` is the (hart, privilege) pair this kernel
/// runs as, which is 1 on both boards here: context 0 is hart 0 in
/// M-mode, context 1 is hart 0 in S-mode.
///
/// Returns false when S-mode cannot drive the controller. On T-Head
/// parts a delegation bit at `0x1F_FFFC` must be set from M-mode
/// before S-mode accesses take effect, and if firmware never set it
/// the PLIC silently swallows every write. Refusing loudly beats
/// booting into a system that takes no external interrupts and cannot
/// say why.
pub fn init_plic(base: usize, context: usize) -> bool {
    // SAFETY: the caller passes its board's PLIC base.
    let plic = unsafe { crate::plic::Plic::new(base) };
    if !plic.s_mode_access_works(context) {
        thyra_kernel::kprintln!(
            "PLIC at {base:#x}: S-mode access does not take effect. On a T-Head core \
             this means firmware left the delegation bit at {:#x} clear.",
            crate::plic::THEAD_CTRL
        );
        return false;
    }
    plic.init_context(context);
    PLIC_BASE.store(base, Ordering::Release);
    PLIC_CONTEXT.store(context, Ordering::Release);
    unsafe {
        asm!("csrs sie, {}", in(reg) SIE_SEIE);
    }
    true
}

/// Handler for the supervisor software interrupt, or 0 for none.
static SOFT_HANDLER: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// Register a handler for a local interrupt. Only [`IRQ_SOFT`] is
/// supported today: external lines need the PLIC, which is not written
/// yet, and a silent no-op for those would be worse than a refusal.
pub fn irq_register(line: usize, handler: fn()) {
    if line == IRQ_SOFT {
        SOFT_HANDLER.store(handler as usize, Ordering::Release);
        unsafe {
            asm!("csrs sie, {}", in(reg) SIE_SSIE);
        }
        return;
    }
    if line < EXTERNAL_BASE {
        thyra_kernel::kprintln!(
            "irq_register({line}): local line {line} has no handler slot; \
             use IRQ_SOFT, or EXTERNAL_BASE + <plic source>"
        );
        return;
    }
    let src = line - EXTERNAL_BASE;
    let base = PLIC_BASE.load(Ordering::Acquire);
    if base == 0 {
        thyra_kernel::kprintln!("irq_register: PLIC source {src} needs a PLIC; none adopted");
        return;
    }
    if src == 0 || src >= MAX_SOURCES {
        thyra_kernel::kprintln!("irq_register: PLIC source {src} out of range (1..{MAX_SOURCES})");
        return;
    }
    EXT_HANDLERS[src].store(handler as usize, Ordering::Release);
    // SAFETY: `base` was validated in `init_plic`.
    let plic = unsafe { crate::plic::Plic::new(base) };
    plic.enable(PLIC_CONTEXT.load(Ordering::Acquire), src, 1);
}

/// What is currently registered for `line`, if anything.
///
/// Exists so a measurement can borrow a line that already has an owner:
/// the suite's interrupt-latency case needs to time a real PLIC-routed
/// interrupt, and the only peripheral wired on these boards is the
/// console, whose own handler owns that line. Save, substitute,
/// restore.
pub fn irq_handler(line: usize) -> Option<fn()> {
    let raw = if line == IRQ_SOFT {
        SOFT_HANDLER.load(Ordering::Acquire)
    } else if line >= EXTERNAL_BASE {
        let src = line - EXTERNAL_BASE;
        EXT_HANDLERS.get(src).map(|h| h.load(Ordering::Acquire)).unwrap_or(0)
    } else {
        0
    };
    // SAFETY: only ever stored from a `fn()` in `irq_register`.
    (raw != 0).then(|| unsafe { core::mem::transmute::<usize, fn()>(raw) })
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
    if scause == SCAUSE_S_EXT {
        let base = PLIC_BASE.load(Ordering::Acquire);
        if base != 0 {
            // SAFETY: validated in `init_plic`.
            let plic = unsafe { crate::plic::Plic::new(base) };
            let ctx = PLIC_CONTEXT.load(Ordering::Acquire);
            // Drain: one external interrupt can stand for several
            // pending sources, and leaving one unclaimed would fire
            // this trap forever.
            while let Some(src) = plic.claim(ctx) {
                let h = EXT_HANDLERS
                    .get(src as usize)
                    .map(|s| s.load(Ordering::Acquire))
                    .unwrap_or(0);
                if h != 0 {
                    // SAFETY: only ever stored from a `fn()`.
                    let f: fn() = unsafe { core::mem::transmute(h) };
                    f();
                } else {
                    // Report once and mask it: an unhandled source
                    // that stays enabled is a livelock, not a warning.
                    thyra_kernel::kprintln!("unhandled PLIC source {src}, masking it");
                    plic.disable(ctx, src as usize);
                }
                // Complete regardless, or the source stays masked.
                plic.complete(ctx, src);
            }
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
