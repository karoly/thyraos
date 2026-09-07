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

// ---- secondary cores -------------------------------------------------------

/// How many cores this arch can name, and so how many stack blocks and
/// MPIDR slots it keeps.
const MAX_CORES: usize = thyra_kernel::sched::MAX_CORES;

/// One block per core, carved into the five per-mode stacks by the
/// entry stub. `SEC_BLOCK` in `boot.s` is the same number; they have to
/// agree, and the stub is where the carving is described.
///
/// Slot 0 exists and is unused: the boot core runs on the stacks the
/// linker script gives it. Paying 32 KiB of `.bss` for a slot nothing
/// enters is cheaper than an index that means different things in
/// assembly and in Rust.
const SEC_BLOCK: usize = 0x8000;

/// The procedure standard wants an 8-byte-aligned stack, and a bare
/// `[u8; N]` has alignment 1: the first `strd` a secondary's compiler
/// emits to spill a register pair faults on a misaligned one, with no
/// vectors installed yet to say so. That is exactly how the first
/// version of this board's bring-up probe died.
#[repr(C, align(16))]
struct SecondaryStacks([[u8; SEC_BLOCK]; MAX_CORES]);

#[no_mangle]
static mut _THYRA_SECONDARY_STACKS: SecondaryStacks =
    SecondaryStacks([[0; SEC_BLOCK]; MAX_CORES]);

/// Which core the primary is currently starting. The entry stub reads
/// its index from here; bring-up is serialized by the caller, which
/// waits for the online bit before starting another.
#[no_mangle]
static mut _THYRA_PENDING_CORE: usize = 0;

/// Cores that reached Rust on their own stacks, adopted the primary's
/// translation tables and finished their own setup. Evidence, not
/// intent: bit N is set by core N itself. Core 0 is online by virtue
/// of being the one asking.
static ONLINE: AtomicUsize = AtomicUsize::new(1);

/// Each core's MPIDR as it reported itself, `usize::MAX` for a core
/// that has never run.
static CORE_MPIDR: [AtomicUsize; MAX_CORES] =
    [const { AtomicUsize::new(usize::MAX) }; MAX_CORES];

extern "C" {
    /// The entry stub in `boot.s`, and a secondary's first instruction.
    fn _thyra_secondary_start();
}

/// Where to point a core that is about to be released from reset.
///
/// How it is released is the board's business: this arch has no PSCI
/// to ask, so the platform writes this address wherever its reset
/// controller reads an entry point from.
pub fn secondary_entry() -> usize {
    _thyra_secondary_start as *const () as usize
}

/// Which cores have reported themselves online.
pub fn online_mask() -> usize {
    ONLINE.load(Ordering::Acquire)
}

/// The MPIDR core `i` reported, or `None` if it has never run.
pub fn core_mpidr(i: usize) -> Option<usize> {
    let v = CORE_MPIDR.get(i)?.load(Ordering::Acquire);
    (v != usize::MAX).then_some(v)
}

/// Name the core that is about to be started, and make DRAM the truth
/// for everything it touches before its MMU is on.
///
/// A core released from reset runs with its caches off: it reads DRAM
/// directly, so anything still dirty here is invisible to it, and it
/// writes DRAM directly, so anything cached here for those addresses
/// becomes stale the moment it does. Both halves matter, and the
/// second one bites later and stranger: the secondary's own stack,
/// written before its MMU is on, would be read back through a line
/// this core still held.
///
/// So: clean, to publish what the secondary must read, then invalidate,
/// so nothing is left to contradict what it writes. The tables are only
/// cleaned; the secondary reads those through its MMU, coherently.
pub fn prepare_secondary(core: usize) {
    // SAFETY: the target core is still in reset, so nothing else is
    // reading or writing any of this, and this core does not use the
    // secondary stacks itself.
    unsafe {
        _THYRA_PENDING_CORE = core;
        let pending = core::ptr::addr_of!(_THYRA_PENDING_CORE) as usize;
        let stacks = core::ptr::addr_of!(_THYRA_SECONDARY_STACKS) as usize;
        let stacks_len = core::mem::size_of::<SecondaryStacks>();
        dcache_clean(pending, core::mem::size_of::<usize>());
        dcache_clean(stacks, stacks_len);
        dcache_invalidate(pending, core::mem::size_of::<usize>());
        dcache_invalidate(stacks, stacks_len);
    }
    crate::mmu::publish();
}

/// A secondary core's Rust entry, called from the stub in `boot.s` on
/// that core's own stacks, with its MMU and caches still off.
///
/// The order is the whole content of this function. Every Rust atomic
/// compiles to `LDREX`/`STREX`, which is UNPREDICTABLE on the
/// Strongly-Ordered memory a core sees with its MMU off, so the
/// primary's table has to be adopted before anything that locks,
/// counts, or reports. Adopting it is also what puts this core in the
/// same coherency domain as the primary, which is what makes shared
/// memory mean anything afterwards.
#[no_mangle]
extern "C" fn _thyra_secondary_main(core: usize) -> ! {
    let ttbr0 = crate::mmu::ttbr0();
    if ttbr0 == 0 {
        // The primary never published a table. There is nothing safe to
        // do next and no way to say so, since even a lock would hang.
        crate::park();
    }
    // SAFETY: this core's own configuration, and a table the primary
    // built, flushed and published before releasing us.
    unsafe {
        crate::mmu::set_smp_mode();
        crate::mmu::l1_dcache_invalidate();
        crate::mmu::apply(ttbr0);
    }

    // Atomics work from here, so the core can start saying things.
    init_cpu();
    // The GICv2 CPU interface (PMR, CTLR) is banked per core, so this
    // core has to open its own. The distributor write repeats the
    // primary's and is harmless.
    gic().init();

    CORE_MPIDR[core.min(MAX_CORES - 1)].store(mpidr(), Ordering::Release);

    // Adopt this core's idle thread, then open the two interrupts that
    // drive it. Both are banked per core: the generic timer is the
    // core's own, and GICD_ISENABLER0 covers intids below 32 for the
    // core that writes it, so neither can be inherited from the
    // primary. The kernel lets only core 0 advance the global tick;
    // this one's timer exists to preempt it.
    // SAFETY: this core has not scheduled anything yet, and the slot is
    // the one `init_smp` reserved for it.
    unsafe { thyra_kernel::sched::secondary_start(core) };
    let gic = gic();
    gic.enable(TIMER_INTID_S);
    gic.enable(TIMER_INTID_NS);
    gic.enable(RESCHED_SGI);
    adopt_cntfrq();
    timer_rearm();

    // Said before interrupts open, not after. Everything this core
    // needs is in place by now, and the first thing an open mask buys
    // is a timer interrupt that reschedules: on the board, core 1 was
    // preempted into a real thread between the two instructions and
    // never came back to this line, so it ran the kernel perfectly
    // while reporting itself absent.
    ONLINE.fetch_or(1 << core.min(MAX_CORES - 1), Ordering::AcqRel);

    // SAFETY: this core's own timer and interrupt mask, with everything
    // it needs to service one now in place.
    unsafe {
        asm!("mcr p15, 0, {}, c14, c2, 1", in(reg) 1u32); // CNTP_CTL: enable
        asm!("cpsie i");
    }

    // The idle thread's body. A context switch out of an interrupt
    // leaves this stack and comes back to it.
    loop {
        wait_for_interrupt();
    }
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

/// The boot core's `CNTFRQ`, and the counter interval one kernel tick
/// is worth, both published once.
///
/// `CNTFRQ` is per-core and firmware only ever programmed the core it
/// ran on, so a secondary that asks its own reads zero. Deriving the
/// re-arm interval from it every time therefore arms a secondary's
/// timer for zero counts, and a timer that expires the moment it is
/// armed never lets its core out of the interrupt handler: on this
/// board core 1 took 7.7 million timer interrupts to core 0's 1969,
/// picked up one thread and then made no further progress at all,
/// while still looking online and healthy from core 0.
static CNTFRQ_HZ: AtomicUsize = AtomicUsize::new(0);
static TICK_COUNTS: AtomicUsize = AtomicUsize::new(0);

/// Bring up the GIC and the generic timer at [`timer::TICK_HZ`].
pub fn init_irqs_and_timer(gicd: usize, gicc: usize) {
    GICD.store(gicd, Ordering::Relaxed);
    GICC.store(gicc, Ordering::Relaxed);
    let gic = gic();
    gic.init();
    gic.enable(TIMER_INTID_S);
    gic.enable(TIMER_INTID_NS);

    // Read the frequency once, here, on the core whose copy firmware
    // actually programmed, and publish what every core needs from it.
    let freq: u32;
    // SAFETY: reading this core's own timer frequency register.
    unsafe { asm!("mrc p15, 0, {}, c14, c0, 0", out(reg) freq) };
    CNTFRQ_HZ.store(freq as usize, Ordering::Release);
    TICK_COUNTS.store((freq / timer::TICK_HZ as u32) as usize, Ordering::Release);

    timer_rearm();
    unsafe {
        asm!("mcr p15, 0, {}, c14, c2, 1", in(reg) 1u32); // CNTP_CTL: enable
        asm!("cpsie i");
    }
}

/// Give this core the frequency the boot core was given, so anything
/// that reads `CNTFRQ` here (`measure_cpu_hz`, the counter helpers)
/// gets the same answer.
///
/// Best effort: the register is writable only from Secure PL1. The
/// re-arm interval does not depend on this succeeding, which is the
/// point of publishing it separately.
fn adopt_cntfrq() {
    let hz = CNTFRQ_HZ.load(Ordering::Acquire) as u32;
    if hz != 0 {
        // SAFETY: this core's own timer frequency register.
        unsafe { asm!("mcr p15, 0, {}, c14, c0, 0", in(reg) hz) };
    }
}

fn timer_rearm() {
    let counts = TICK_COUNTS.load(Ordering::Relaxed) as u32;
    // SAFETY: this core's own timer compare value.
    unsafe {
        asm!("mcr p15, 0, {}, c14, c2, 0", in(reg) counts); // CNTP_TVAL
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
        // Enabling a shared interrupt is not enough: out of reset it
        // targets no core at all and is simply never delivered. Send it
        // to whichever core is asking, which is the one that just said
        // it wants to handle it.
        gic().set_target(intid as u32, 1 << thyra_kernel::sched::core_id());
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

/// SGI used to tell another core "you have work". The handler does
/// nothing on purpose: arriving is the whole message, and the dispatch
/// tail reschedules anyway.
pub const RESCHED_SGI: u32 = 15;

fn resched_ipi() {}

/// Send `intid` to one other core (GICD_SGIR, target-list filter 0b00
/// with an explicit CPU bitmask).
///
/// The bitmask is over GIC CPU-interface numbers, which on a
/// single-cluster part are the scheduler's core indices. A part with
/// more than one cluster would need the mapping the arrival path
/// records, not this assumption.
pub fn sgi_to(target: usize, intid: u32) {
    let gicd = GICD.load(Ordering::Relaxed);
    if gicd != 0 {
        let v = ((1u32 << (target & 7)) << 16) | (intid & 0xf);
        // SAFETY: the distributor base published by the platform.
        unsafe { core::ptr::write_volatile((gicd + 0xF00) as *mut u32, v) };
    }
}

/// Wire the reschedule IPI on the calling core and publish the kernel's
/// cross-core kick. Without it a core idling in `wfi` only learns about
/// new work at its next timer tick, which at 100 Hz is up to 10 ms late.
pub fn init_ipi() {
    irq_register(RESCHED_SGI as usize, resched_ipi);
    thyra_kernel::sched::set_ipi(|core| sgi_to(core, RESCHED_SGI));
}

/// Interrupts taken per core, and the last intid each one saw. Bring-up
/// evidence: "is that core taking interrupts at all" is otherwise only
/// answerable by inference.
static IRQ_COUNT: [AtomicUsize; MAX_CORES] = [const { AtomicUsize::new(0) }; MAX_CORES];
static LAST_INTID: [AtomicUsize; MAX_CORES] = [const { AtomicUsize::new(usize::MAX) }; MAX_CORES];

/// `(interrupts taken, last intid)` for core `i`.
pub fn irq_stats(i: usize) -> (usize, Option<usize>) {
    let n = IRQ_COUNT[i.min(MAX_CORES - 1)].load(Ordering::Relaxed);
    let last = LAST_INTID[i.min(MAX_CORES - 1)].load(Ordering::Relaxed);
    (n, (last != usize::MAX).then_some(last))
}

#[no_mangle]
extern "C" fn armv7a_irq_handler() {
    thyra_kernel::irq::handler(|| {
        let gic = gic();
        let iar = gic.ack();
        let intid = iar & 0x3ff;
        let me = core_id().min(MAX_CORES - 1);
        IRQ_COUNT[me].fetch_add(1, Ordering::Relaxed);
        LAST_INTID[me].store(intid as usize, Ordering::Relaxed);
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
