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

const CAUSE_INT: u64 = 1 << 63;

/// The CSRs and interrupt numbers of the privilege level this build
/// runs at. RISC-V gives the same three local interrupts different
/// cause codes per level (software 1/3, timer 5/7, external 9/11 for
/// S/M), and the machinery behind them differs more than the numbers:
/// S-mode raises its own software interrupt by writing `sip.SSIP` and
/// asks SBI for the next timer event, while in M-mode `mip.MSIP` and
/// `mip.MTIP` are read-only and both are driven by memory-mapped words
/// in the CLINT, which nobody else owns because there is no firmware
/// beneath us. Everything below this module is privilege-neutral.
#[cfg(not(feature = "m-mode"))]
mod pl {
    use core::arch::asm;

    pub const CAUSE_TIMER: u64 = super::CAUSE_INT | 5;
    /// The software interrupt is the RISC-V counterpart of an NVIC
    /// pend or a GIC software-generated interrupt. No PLIC is
    /// involved, so it works on any RISC-V board including one whose
    /// external-interrupt controller is not up yet.
    pub const CAUSE_SOFT: u64 = super::CAUSE_INT | 1;
    /// External interrupt: the cause the PLIC raises.
    pub const CAUSE_EXT: u64 = super::CAUSE_INT | 9;
    pub const IE_TIMER: u64 = 1 << 5;
    pub const IE_SOFT: u64 = 1 << 1;
    pub const IE_EXT: u64 = 1 << 9;
    const IP_SOFT: u64 = 1 << 1;
    /// sstatus.SIE
    pub const STATUS_IE: usize = 1 << 1;

    pub fn ie_enable(bits: u64) {
        unsafe { asm!("csrs sie, {}", in(reg) bits) }
    }

    pub fn irq_save() -> usize {
        let old: usize;
        unsafe { asm!("csrrci {}, sstatus, 2", out(reg) old) };
        old
    }

    pub fn irq_enable() {
        unsafe { asm!("csrsi sstatus, 2") }
    }

    pub fn set_trap_vector(addr: u64) {
        unsafe { asm!("csrw stvec, {}", in(reg) addr) } // low bits 0 = direct mode
    }

    pub fn cause() -> u64 {
        let v: u64;
        unsafe { asm!("csrr {}, scause", out(reg) v) };
        v
    }

    pub fn epc() -> u64 {
        let v: u64;
        unsafe { asm!("csrr {}, sepc", out(reg) v) };
        v
    }

    pub fn tval() -> u64 {
        let v: u64;
        unsafe { asm!("csrr {}, stval", out(reg) v) };
        v
    }

    /// `sip.SSIP` is writable from S-mode, so raising the software
    /// interrupt on ourselves is one CSR set.
    pub fn soft_raise() {
        unsafe { asm!("csrs sip, {}", in(reg) IP_SOFT) }
    }

    pub fn soft_clear() {
        unsafe { asm!("csrc sip, {}", in(reg) IP_SOFT) }
    }

    /// The `time` CSR ticks at the platform timebase; readable from
    /// S-mode because M-mode firmware delegates the counter (OpenSBI
    /// does).
    pub fn now() -> u64 {
        let v: u64;
        unsafe { asm!("rdtime {}", out(reg) v, options(nomem, nostack)) };
        v
    }

    /// SBI TIME extension: set_timer(stime_value).
    pub fn timer_set(next: u64) {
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

    /// Whether the timer can be armed at all. Under SBI it always can.
    pub fn timer_ready() -> bool {
        true
    }
}

#[cfg(feature = "m-mode")]
mod pl {
    use core::arch::asm;
    use core::ptr::{read_volatile, write_volatile};
    use core::sync::atomic::{AtomicUsize, Ordering};

    pub const CAUSE_TIMER: u64 = super::CAUSE_INT | 7;
    pub const CAUSE_SOFT: u64 = super::CAUSE_INT | 3;
    pub const CAUSE_EXT: u64 = super::CAUSE_INT | 11;
    pub const IE_TIMER: u64 = 1 << 7;
    pub const IE_SOFT: u64 = 1 << 3;
    pub const IE_EXT: u64 = 1 << 11;
    /// mstatus.MIE
    pub const STATUS_IE: usize = 1 << 3;

    /// The CLINT, adopted through [`super::init_clint`]. Hart 0 offsets
    /// only: `boot.s` parks every other hart.
    static CLINT: AtomicUsize = AtomicUsize::new(0);
    const MSIP_HART0: usize = 0x0;
    const MTIMECMP_HART0: usize = 0x4000;
    const MTIME: usize = 0xBFF8;

    pub fn set_clint(base: usize) {
        CLINT.store(base, Ordering::Release);
    }

    fn clint() -> usize {
        CLINT.load(Ordering::Acquire)
    }

    pub fn ie_enable(bits: u64) {
        unsafe { asm!("csrs mie, {}", in(reg) bits) }
    }

    pub fn irq_save() -> usize {
        let old: usize;
        unsafe { asm!("csrrci {}, mstatus, 8", out(reg) old) };
        old
    }

    pub fn irq_enable() {
        unsafe { asm!("csrsi mstatus, 8") }
    }

    pub fn set_trap_vector(addr: u64) {
        unsafe { asm!("csrw mtvec, {}", in(reg) addr) } // low bits 0 = direct mode
    }

    pub fn cause() -> u64 {
        let v: u64;
        unsafe { asm!("csrr {}, mcause", out(reg) v) };
        v
    }

    pub fn epc() -> u64 {
        let v: u64;
        unsafe { asm!("csrr {}, mepc", out(reg) v) };
        v
    }

    pub fn tval() -> u64 {
        let v: u64;
        unsafe { asm!("csrr {}, mtval", out(reg) v) };
        v
    }

    /// `mip.MSIP` is read-only: the software interrupt is pended and
    /// cleared through the CLINT's per-hart msip word.
    pub fn soft_raise() {
        let b = clint();
        if b != 0 {
            unsafe { write_volatile((b + MSIP_HART0) as *mut u32, 1) }
        }
    }

    pub fn soft_clear() {
        let b = clint();
        if b != 0 {
            unsafe { write_volatile((b + MSIP_HART0) as *mut u32, 0) }
        }
    }

    /// CLINT mtime. NOT the `time` CSR: with no firmware beneath us
    /// there is nothing to emulate it, and on the K210's Rocket core
    /// `rdtime` traps as an illegal instruction.
    pub fn now() -> u64 {
        let b = clint();
        if b == 0 {
            return 0;
        }
        unsafe { read_volatile((b + MTIME) as *const u64) }
    }

    /// Writing mtimecmp above mtime also clears the pending bit; that
    /// is the whole acknowledge protocol.
    pub fn timer_set(next: u64) {
        let b = clint();
        if b != 0 {
            unsafe { write_volatile((b + MTIMECMP_HART0) as *mut u64, next) }
        }
    }

    /// The timer IS the CLINT here, so one must have been adopted.
    pub fn timer_ready() -> bool {
        if clint() == 0 {
            thyra_kernel::kprintln!(
                "init_irqs_and_timer: no CLINT adopted; call init_clint first. \
                 Without it there is no timer and no software interrupt."
            );
            return false;
        }
        true
    }
}

/// The interrupt line the software interrupt is registered under: its
/// cause code at this privilege level (1 in S-mode, 3 in M-mode), so
/// the number is not invented here.
pub const IRQ_SOFT: usize = (pl::CAUSE_SOFT & 0xff) as usize;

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
/// runs as: hart 0 in S-mode is context 1 on the S-mode boards here,
/// and hart 0 in M-mode is context 0 on the K210.
///
/// Returns false when this privilege level cannot drive the
/// controller. On T-Head parts a delegation bit at `0x1F_FFFC` must be
/// set from M-mode before S-mode accesses take effect, and if firmware
/// never set it the PLIC silently swallows every write. Refusing
/// loudly beats booting into a system that takes no external
/// interrupts and cannot say why.
pub fn init_plic(base: usize, context: usize) -> bool {
    // SAFETY: the caller passes its board's PLIC base.
    let plic = unsafe { crate::plic::Plic::new(base) };
    if !plic.access_works(context) {
        thyra_kernel::kprintln!(
            "PLIC at {base:#x}: context {context} ignores configuration writes. On a \
             T-Head core this means firmware left the delegation bit at {:#x} clear.",
            crate::plic::THEAD_CTRL
        );
        return false;
    }
    plic.init_context(context);
    PLIC_BASE.store(base, Ordering::Release);
    PLIC_CONTEXT.store(context, Ordering::Release);
    pl::ie_enable(pl::IE_EXT);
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
        pl::ie_enable(pl::IE_SOFT);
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

/// Raise the software interrupt on this core.
pub fn soft_irq_self() {
    pl::soft_raise();
}

/// The platform timebase ticks independently of the CPU clock; QEMU
/// virt runs it at 10 MHz, the K210's CLINT at 7.8 MHz. Set by
/// `init_irqs_and_timer`, used to re-arm each tick.
static TIMER_DELTA: AtomicU64 = AtomicU64::new(0);

/// Ticks of the platform timebase since reset: the `time` CSR under
/// SBI, the CLINT's mtime in M-mode.
pub fn timebase_now() -> u64 {
    pl::now()
}

/// Adopt the CLINT (M-mode only). The timer and the software-interrupt
/// word live in it, so this must run before [`init_irqs_and_timer`]
/// and before anything raises [`IRQ_SOFT`].
#[cfg(feature = "m-mode")]
pub fn init_clint(base: usize) {
    pl::set_clint(base);
}

/// Install the trap vector, arm the tick timer at [`timer::TICK_HZ`],
/// and enable timer interrupts. The timer is the SBI TIME extension
/// under SBI, and the CLINT's `mtimecmp` in M-mode, where
/// [`init_clint`] must already have run.
pub fn init_irqs_and_timer(timebase_hz: u64) {
    extern "C" {
        static _trap_vector: u8;
    }
    pl::set_trap_vector(core::ptr::addr_of!(_trap_vector) as u64);

    if !pl::timer_ready() {
        return; // said why already; a vector with no tick beats neither
    }
    TIMER_DELTA.store(timebase_hz / timer::TICK_HZ, Ordering::Relaxed);
    timer_rearm();
    pl::ie_enable(pl::IE_TIMER);
    pl::irq_enable();
}

/// Sleep until the next interrupt.
pub fn wait_for_interrupt() {
    unsafe {
        asm!("wfi", options(nomem, nostack));
    }
}

/// Mask IRQs, returning the previous status CSR.
pub fn irq_save() -> usize {
    pl::irq_save()
}

pub fn irq_restore(flags: usize) {
    if flags & pl::STATUS_IE != 0 {
        pl::irq_enable();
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

fn timer_rearm() {
    pl::timer_set(pl::now() + TIMER_DELTA.load(Ordering::Relaxed));
}

#[no_mangle]
extern "C" fn riscv_trap_handler() {
    let cause = pl::cause();
    if cause == pl::CAUSE_SOFT {
        // Clear before dispatching: the handler may raise it again,
        // and clearing afterwards would swallow that.
        pl::soft_clear();
        thyra_kernel::sched::enter_irq();
        let h = SOFT_HANDLER.load(Ordering::Acquire);
        if h != 0 {
            // SAFETY: only ever stored from a `fn()` in `irq_register`.
            let f: fn() = unsafe { core::mem::transmute(h) };
            f();
        }
        thyra_kernel::sched::exit_irq();
        thyra_kernel::sched::maybe_preempt();
        return;
    }
    if cause == pl::CAUSE_EXT {
        thyra_kernel::sched::enter_irq();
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
        thyra_kernel::sched::exit_irq();
        thyra_kernel::sched::maybe_preempt();
        return;
    }
    if cause == pl::CAUSE_TIMER {
        timer_rearm();
        timer::tick();
        // Timer re-armed first, so a preempted thread's clock keeps
        // running; if this switches away, we resume right here.
        thyra_kernel::sched::maybe_preempt();
        return;
    }

    let (epc, tval) = (pl::epc(), pl::tval());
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
    let code = (cause & 0xff) as usize;
    let name = if cause & CAUSE_INT != 0 {
        INTERRUPTS.get(code).copied().unwrap_or("unknown interrupt")
    } else {
        EXCEPTIONS.get(code).copied().unwrap_or("unknown exception")
    };
    kprintln!(
        "\nFATAL TRAP: {name} (cause {cause:#x}), epc {epc:#x}, tval {tval:#x}"
    );
    crate::park()
}
