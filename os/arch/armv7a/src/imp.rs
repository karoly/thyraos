//! The real ARMv7-A implementation (compiled only for the arm target).

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};

use thyra_drivers::gicv2::{GicV2, SPURIOUS};
use thyra_kernel::{kprintln, timer};

global_asm!(include_str!("boot.s"));
global_asm!(include_str!("vectors.s"));
global_asm!(include_str!("switch.s"));

extern "C" {
    fn _thyra_switch(save: *mut *mut u8, load: *mut u8);
    fn _thyra_thread_tramp();
    static _vector_table: u8;
}

/// Physical-timer PPIs. Which one the CP15 `CNTP_*` registers drive
/// depends on the security state we inherited: in Secure PL1 they are the
/// *secure* physical timer, which signals PPI 29; in Non-secure PL1 they
/// are the non-secure timer on PPI 30 (the aarch64 port's EL1 case).
/// U-Boot hands off in Secure SVC on this SoC, but rather than depend on
/// that, enable both and treat either as the tick.
const TIMER_INTID_S: u32 = 29;
const TIMER_INTID_NS: u32 = 30;

static GICD: AtomicUsize = AtomicUsize::new(0);
static GICC: AtomicUsize = AtomicUsize::new(0);

fn gic() -> GicV2 {
    // SAFETY: bases published by the platform in `init_irqs_and_timer`.
    unsafe { GicV2::new(GICD.load(Ordering::Relaxed), GICC.load(Ordering::Relaxed)) }
}

/// Install the vector table and put the core in a known state. Call first
/// in `kmain`: U-Boot leaves VBAR pointing at its own handlers.
pub fn init_cpu() {
    unsafe {
        let vbar = core::ptr::addr_of!(_vector_table) as u32;
        asm!("mcr p15, 0, {}, c12, c0, 0", in(reg) vbar); // VBAR
        // SCTLR: clear A (strict alignment) so unaligned accesses work as
        // the compiler assumes, keep the rest as the bootloader left it.
        let mut sctlr: u32;
        asm!("mrc p15, 0, {}, c1, c0, 0", out(reg) sctlr);
        sctlr &= !(1 << 1);
        asm!("mcr p15, 0, {}, c1, c0, 0", in(reg) sctlr);
        asm!("dsb", "isb");
    }
}

/// This core's affinity register: the identity the hardware gives it.
pub fn mpidr() -> usize {
    let v: u32;
    // SAFETY: reading this core's own identification register.
    unsafe {
        asm!("mrc p15, 0, {}, c0, c0, 5", out(reg) v, options(nomem, nostack));
    }
    v as usize
}

/// Which core is executing, as the scheduler numbers them.
///
/// `TPIDRPRW` holds it, which costs one instruction. That matters
/// because every critical section asks, and on the aarch64 port the
/// same question answered by scanning a table cost 703 ns per empty
/// `with_irqs_off`.
///
/// Deriving it from [`mpidr`] instead would mean deciding, on every
/// call, which affinity field a given SoC puts the core number in:
/// Aff0 here, Aff1 as well on a multi-cluster part. That decision
/// belongs to bring-up, which is the code that knows which core it
/// just started, and which writes the answer down once.
pub fn core_id() -> usize {
    let v: u32;
    // SAFETY: reading this core's own thread-id register, which
    // nothing else on this port uses.
    unsafe {
        asm!("mrc p15, 0, {}, c13, c0, 4", out(reg) v, options(nomem, nostack));
    }
    v as usize
}

/// Stamp `i` as this core's scheduler index.
///
/// The boot core's is stamped in `boot.s` before any Rust runs, not
/// here: `TPIDRPRW` is UNKNOWN out of reset, and one call to
/// [`core_id`] before the stamp would index the scheduler's per-core
/// arrays with whatever the register happened to contain.
///
/// # Safety
/// `i` must be the index this core was actually started as, and below
/// `MAX_CORES`. Two cores claiming one index share a run queue slot.
pub unsafe fn set_core_index(i: usize) {
    asm!("mcr p15, 0, {}, c13, c0, 4", "isb", in(reg) i as u32);
}

/// Current SCTLR, for boot-time diagnosis of the inherited state.
pub fn sctlr() -> u32 {
    let v: u32;
    unsafe {
        asm!("mrc p15, 0, {}, c1, c0, 0", out(reg) v, options(nomem, nostack));
    }
    v
}

/// Enable the I and D caches under the INHERITED translation tables.
///
/// Safe only when the D-cache holds no valid lines for memory we care
/// about: after U-Boot's `dcache flush` (clean+invalidate) that holds.
/// The I-cache is invalidated here before enabling. Whether this makes
/// memory fast depends on the inherited page tables' attribute bits;
/// the memlat probe is the judge, not this function.
pub fn enable_caches() {
    unsafe {
        asm!("mcr p15, 0, {}, c7, c5, 0", in(reg) 0u32); // ICIALLU
        let mut sctlr: u32;
        asm!("mrc p15, 0, {}, c1, c0, 0", out(reg) sctlr);
        sctlr |= (1 << 2) | (1 << 12); // C | I
        asm!("mcr p15, 0, {}, c1, c0, 0", in(reg) sctlr);
        asm!("dsb", "isb");
    }
}

/// Clean D-cache lines covering [addr, addr+len) to DRAM (DCCMVAC).
/// Steps 32 bytes: the smallest ARMv7-A line, safe on any actual size.
pub fn dcache_clean(addr: usize, len: usize) {
    let mut a = addr & !31;
    while a < addr + len {
        unsafe { asm!("mcr p15, 0, {}, c7, c10, 1", in(reg) a) };
        a += 32;
    }
    unsafe { asm!("dsb") };
}

/// Invalidate D-cache lines covering [addr, addr+len) (DCIMVAC): the
/// next read comes from DRAM. Any dirty local write in range is LOST;
/// callers own that contract.
pub fn dcache_invalidate(addr: usize, len: usize) {
    let mut a = addr & !31;
    while a < addr + len {
        unsafe { asm!("mcr p15, 0, {}, c7, c6, 1", in(reg) a) };
        a += 32;
    }
    unsafe { asm!("dsb") };
}

/// Bring up the GIC and the generic timer at [`timer::TICK_HZ`].
pub fn init_irqs_and_timer(gicd: usize, gicc: usize) {
    GICD.store(gicd, Ordering::Relaxed);
    GICC.store(gicc, Ordering::Relaxed);
    let gic = gic();
    gic.init();
    gic.enable(TIMER_INTID_S);
    gic.enable(TIMER_INTID_NS);

    timer_rearm();
    unsafe {
        asm!("mcr p15, 0, {}, c14, c2, 1", in(reg) 1u32); // CNTP_CTL: enable
        asm!("cpsie i");
    }
}

fn timer_rearm() {
    unsafe {
        let freq: u32;
        asm!("mrc p15, 0, {}, c14, c0, 0", out(reg) freq); // CNTFRQ
        let ticks = freq / timer::TICK_HZ as u32;
        asm!("mcr p15, 0, {}, c14, c2, 0", in(reg) ticks); // CNTP_TVAL
    }
}

/// 64-bit physical count of the generic timer.
fn cntpct() -> u64 {
    let (lo, hi): (u32, u32);
    unsafe {
        asm!("mrrc p15, 0, {}, {}, c14", out(reg) lo, out(reg) hi, options(nomem, nostack));
    }
    ((hi as u64) << 32) | lo as u64
}

/// PMU cycle counter (32-bit; wraps every ~5 s at 800 MHz, so the
/// measurement window below must stay well under that).
fn pmccntr() -> u32 {
    let v: u32;
    unsafe {
        asm!("mrc p15, 0, {}, c9, c13, 0", out(reg) v, options(nomem, nostack));
    }
    v
}

/// Measure the CPU clock instead of trusting a transcribed constant.
///
/// The generic timer runs at `CNTFRQ` independently of the core clock,
/// so counting CPU cycles across a fixed number of timer ticks gives the
/// real frequency, and follows DVFS or a bootloader that configured the
/// part differently than expected. Returns 0 if the reference is absent.
pub fn measure_cpu_hz() -> u32 {
    let freq: u32;
    unsafe {
        asm!("mrc p15, 0, {}, c14, c0, 0", out(reg) freq); // CNTFRQ
    }
    if freq == 0 {
        return 0;
    }

    unsafe {
        // PMCR: enable, reset the cycle counter, and clear the /64
        // divider so PMCCNTR counts every cycle.
        let mut pmcr: u32;
        asm!("mrc p15, 0, {}, c9, c12, 0", out(reg) pmcr);
        pmcr = (pmcr | (1 << 0) | (1 << 2)) & !(1 << 3);
        asm!("mcr p15, 0, {}, c9, c12, 0", in(reg) pmcr);
        asm!("mcr p15, 0, {}, c9, c12, 1", in(reg) 1u32 << 31); // PMCNTENSET
        asm!("isb");
    }

    thyra_kernel::timer::measure_cycle_hz(freq, cntpct, || pmccntr() as u64)
}

pub fn wait_for_interrupt() {
    unsafe {
        asm!("wfi", options(nomem, nostack));
    }
}

/// Mask IRQs, returning the previous CPSR.
pub fn irq_save() -> usize {
    let cpsr: u32;
    unsafe {
        asm!("mrs {}, cpsr", "cpsid i", out(reg) cpsr);
    }
    cpsr as usize
}

pub fn irq_restore(flags: usize) {
    // Only restore the I bit; the rest of CPSR belongs to the caller.
    if flags & (1 << 7) == 0 {
        unsafe {
            asm!("cpsie i");
        }
    }
}

/// Unmask IRQs (the trampoline's post-handover enable).
pub fn irq_unmask() {
    unsafe {
        asm!("cpsie i");
    }
}

/// Build the initial `_thyra_switch` frame: r4 = entry, r5 = arg,
/// lr = trampoline (see switch.s for the layout).
///
/// # Safety
/// `top` must be the 8-aligned top of an exclusively-owned stack.
pub unsafe fn init_stack(top: *mut u8, entry: extern "C" fn(usize), arg: usize) -> *mut u8 {
    let frame = ((top as usize & !7) - 36) as *mut u32;
    for i in 0..9 {
        frame.add(i).write(0);
    }
    frame.add(0).write(entry as usize as u32); // r4
    frame.add(1).write(arg as u32); // r5
    frame.add(8).write(_thyra_thread_tramp as *const () as u32); // lr
    frame as *mut u8
}

/// # Safety
/// Standard context-switch contract: IRQs masked, valid frames.
pub unsafe fn context_switch(save: *mut *mut u8, load: *mut u8) {
    _thyra_switch(save, load);
}

/// No MPU/MMU protection wired yet on this port.
pub fn protect_stack(_slot: usize, _base: *mut u8, _len: usize) -> usize {
    0
}
pub fn unprotect_stack(_slot: usize) {}
pub fn unprotect_range(_addr: usize, _len: usize) {}

/// Registered IRQ handlers, indexed by GIC intid (SGIs and PPIs are
/// 0..31, SPIs from 32). Same one-slot-per-line model as armv7em.
const MAX_INTID: usize = 160;
static HANDLERS: thyra_kernel::irq::HandlerTable<MAX_INTID> =
    thyra_kernel::irq::HandlerTable::new("INTID");

pub fn irq_register(intid: usize, handler: fn()) {
    if HANDLERS.set(intid, handler) {
        gic().enable(intid as u32);
    }
}

static TICK: thyra_kernel::irq::TickSource = thyra_kernel::irq::TickSource { rearm: timer_rearm };

/// Pend a software-generated interrupt at THIS core (GICD_SGIR,
/// target-list filter 0b10 = requesting CPU only). The suite's
/// interrupt-latency probe on A-class parts.
pub fn sgi_self(intid: u32) {
    let gicd = GICD.load(Ordering::Relaxed);
    if gicd != 0 {
        unsafe {
            core::ptr::write_volatile((gicd + 0xF00) as *mut u32, (2 << 24) | (intid & 0xF));
        }
    }
}

#[no_mangle]
extern "C" fn armv7a_irq_handler() {
    thyra_kernel::irq::handler(|| {
        let gic = gic();
        let iar = gic.ack();
        let intid = iar & 0x3ff;
        if intid == TIMER_INTID_S || intid == TIMER_INTID_NS {
            thyra_kernel::irq::tick(&TICK);
        } else if intid < SPURIOUS {
            HANDLERS.dispatch(intid as usize, |i| gic.disable(i as u32));
        }
        if intid < SPURIOUS {
            gic.eoi(iar);
        }
    });
}

/// Names for the eight ARMv7-A vector entries.
const VECTOR_NAMES: [&str; 8] = [
    "reset", "undefined instruction", "supervisor call", "prefetch abort",
    "data abort", "reserved", "irq", "fiq",
];

#[no_mangle]
extern "C" fn armv7a_unhandled_exception(vector: u32) -> ! {
    let (dfsr, dfar, ifsr): (u32, u32, u32);
    unsafe {
        asm!("mrc p15, 0, {}, c5, c0, 0", out(reg) dfsr);
        asm!("mrc p15, 0, {}, c6, c0, 0", out(reg) dfar);
        asm!("mrc p15, 0, {}, c5, c0, 1", out(reg) ifsr);
    }
    kprintln!(
        "\nFATAL EXCEPTION: {} (vector {vector}), dfsr {dfsr:#010x}, dfar {dfar:#010x}, ifsr {ifsr:#010x}",
        VECTOR_NAMES[(vector as usize).min(7)]
    );
    crate::park()
}
