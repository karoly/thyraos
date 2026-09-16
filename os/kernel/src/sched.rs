//! Preemptive fixed-priority scheduler with round-robin time slicing,
//! sleep queues, and thread lifecycle (spawn/exit/join).
//!
//! SMP-capable: every mutation happens with interrupts disabled on the
//! running core, and on a multi-core image the big kernel lock makes
//! the section exclusive against the other cores too. A single-core
//! image takes no lock at all, because masked interrupts already are
//! mutual exclusion there; see `smp_live`.
//!
//! Two switch models, chosen by the arch via `BootInfo::deferred_switch`:
//!
//! - **Direct** (aarch64, ARMv7-A, riscv64): `context_switch` swaps
//!   stacks in place, in thread context or from the tail of the IRQ
//!   handler.
//! - **Deferred** (armv7em): `context_switch` only pends PendSV; the swap
//!   runs when the exception fires, asking [`pendsv_swap`] for the stacks.
//!   Coalescing rule: if several reschedules happen before the swap, PREV
//!   keeps pointing at the thread whose registers are still live.
//!
//! **Blocking-loop contract** (because of the deferred model): after
//! marking the current thread non-runnable and calling the scheduler, code
//! must LEAVE the irq-off section and retry its condition in a fresh one;
//! on a deferred arch the suspend only happens once interrupts re-enable.
//! Every blocking primitive gets this from [`crate::waitset::WaitSet`],
//! which implements the loop once; [`sleep`] and [`wait_notify`] are the
//! two direct users of the same rule.

use core::cell::UnsafeCell;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::hook::AtomicHook;
use crate::sync::RawMutex;
use crate::timer;
use crate::waitset::WaitSet;

/// Thread slots. The first `core_count()` are the per-core idle
/// threads, so a four-core image has four fewer available than a
/// single-core one.
///
/// Raising this is close to free for dispatch, because [`pick`] walks
/// [`READY_MASK`] rather than the table. It still costs the static
/// footprint of one `Tcb` per slot, and the mask is a `usize`, so
/// going past 64 slots needs a wider representation.
/// Thread-control blocks, and so the most threads that can exist at
/// once on one core.
///
/// Twenty-four, not the sixteen it began with. Sixteen was chosen when
/// an image was a kernel and an example; one that also carries the file
/// and device userland, the cross-core plane and a loaded program uses
/// most of them before an application spawns anything. MEASURED on the
/// QEMU aarch64 image with the platform linked: three slots free of
/// sixteen, which the suite's own exhaustion test noticed. A TCB is 60
/// bytes, so the eight extra cost 480.
#[cfg(not(feature = "tiny"))]
pub const MAX_THREADS: usize = 24;

/// On a part whose whole RAM is a few kilobytes, twenty-four slots is
/// 1,440 bytes of a budget that small. Eight is enough for a kernel, a
/// timer service, a console pump and a handful of application threads,
/// which is what such a part runs; spawning past it fails and says so,
/// as it does at any size.
#[cfg(feature = "tiny")]
pub const MAX_THREADS: usize = 8;
const IDLE: usize = 0;
pub const IDLE_PRIO: u8 = u8::MAX;

/// Raw task entry point (the [`crate::task::Task`] API hides this behind
/// plain `fn()` / `fn(usize)`). Returning is equivalent to calling [`exit`].
pub type Entry = extern "C" fn(usize);

/// Opaque thread handle returned by spawn, accepted by [`join`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ThreadId(pub(crate) usize);

impl ThreadId {
    /// The TCB slot index (as shown by diagnostics like `ps`).
    pub fn index(&self) -> usize {
        self.0
    }

    /// Rebuild a handle from a `ps`-shown index (for shell-style tools).
    pub fn from_index(i: usize) -> Self {
        Self(i.min(MAX_THREADS - 1))
    }
}

impl core::fmt::Display for ThreadId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpawnError {
    /// All TCB slots are in use (`MAX_THREADS`).
    NoFreeSlot,
    /// This `Task` slot already hosts a thread (release it after join).
    AlreadySpawned,
}

/// The arch services the scheduler needs, captured from `BootInfo` once.
#[derive(Clone, Copy)]
pub struct ArchApi {
    pub irq_save: fn() -> usize,
    pub irq_restore: fn(usize),
    pub init_stack: unsafe fn(*mut u8, Entry, usize) -> *mut u8,
    pub context_switch: unsafe fn(*mut *mut u8, *mut u8),
    pub deferred_switch: bool,
    /// Which core is executing (0 on single-core arches). SMP dispatch
    /// keys every per-core decision on this.
    pub core_id: fn() -> usize,
    /// Unmask interrupts on this core. Called by the thread trampoline
    /// AFTER it has released the critical section a fresh thread
    /// inherits: unmasking earlier (as the arch tramps once did) opens
    /// a window where the tick IRQ re-enters the still-held kernel
    /// lock and then context-switches at depth 2. On the deferred
    /// -switch arch threads already start unmasked, so it may be a
    /// no-op there.
    pub irq_unmask: fn(),
    /// Arm a hardware no-access guard at a task stack's base: an MPU
    /// region on Cortex-M, an unmapped page on aarch64. A no-op on
    /// ARMv7-A and riscv64, where a stack overflow therefore corrupts
    /// silently instead of faulting. Returns the bytes actually made
    /// no-access at the base (0 if nothing was armed), so diagnostics
    /// that read stack memory know how much of it must not be touched.
    pub protect_stack: fn(slot: usize, base: *mut u8, len: usize) -> usize,
    /// Disarm a slot's stack guard. A freed slot's memory may be reused
    /// for anything, since the app pool hands blocks back, and a stale
    /// guard over reused memory faults whoever owns it next.
    pub unprotect_stack: fn(slot: usize),
    /// Disarm any stack guard inside a memory range whose ownership is
    /// changing (see [`unprotect_range`]).
    pub unprotect_range: fn(addr: usize, len: usize),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum State {
    Free,
    Ready,
    Running,
    Sleeping,
    /// Parked on a [`WaitSet`] (or in `wait_notify`); woken by the
    /// primitive, or by the tick when `Tcb::timed`.
    Blocked,
    /// Terminated, awaiting a `join` to recycle the slot.
    Exited,
}

pub(crate) struct Tcb {
    pub(crate) name: &'static str,
    pub(crate) sp: *mut u8,
    pub(crate) state: State,
    /// Effective priority (lower number = more urgent). May be boosted
    /// above `base_prio` by priority inheritance.
    pub(crate) prio: u8,
    pub(crate) base_prio: u8,
    pub(crate) wake_at: u32,
    /// The mutex this thread is currently blocked on (for transitive
    /// priority-inheritance chains); null otherwise.
    pub(crate) blocked_on: *const RawMutex,
    /// Mutexes currently held; effective prio resets when it hits zero.
    pub(crate) held_locks: u8,
    /// The [`WaitSet`] this thread is parked on while Blocked; null
    /// otherwise. Lets `kill` remove the bit and lets a wake path tell a
    /// live bit from a stale one.
    pub(crate) waiting_on: *const WaitSet,
    /// Blocked with a deadline in `wake_at`: the tick readies it.
    pub(crate) timed: bool,
    /// Direct-to-task notification bits (OR-accumulated); the
    /// lightest-weight signal, one word per thread, no object needed.
    pub(crate) notify_bits: u32,
    /// Whether the thread is currently blocked in `wait_notify`.
    pub(crate) notify_waiting: bool,
    /// Ticks this thread was observed running (sampled at each timer
    /// tick): the raw material for CPU-usage percentages.
    pub(crate) run_ticks: u32,
    /// Stack bounds, for diagnostics (watermark scans).
    pub(crate) stack_base: *mut u8,
    pub(crate) stack_len: usize,
    /// Bytes at the stack's base the arch made no-access (its guard);
    /// reading them faults, so scans start above.
    pub(crate) guard_len: usize,
    /// Cores this thread may run on (bit per core). Placement becomes
    /// affinity here; 0 means "no restriction" for older callers.
    pub(crate) affinity: u8,
    /// Core currently executing it while `Running`, else `NO_CORE`.
    pub(crate) on_core: u8,
    /// The thread's real entry and argument. Threads start inside the
    /// kernel trampoline, which hands the critical section over before
    /// calling this (see `thread_trampoline`).
    pub(crate) entry: Option<Entry>,
    pub(crate) arg: usize,
}

/// `Tcb::on_core` when the thread is not running anywhere.
pub(crate) const NO_CORE: u8 = 0xff;

const FREE_TCB: Tcb = Tcb {
    name: "",
    sp: null_mut(),
    state: State::Free,
    prio: IDLE_PRIO,
    base_prio: IDLE_PRIO,
    wake_at: 0,
    blocked_on: core::ptr::null(),
    held_locks: 0,
    waiting_on: core::ptr::null(),
    timed: false,
    notify_bits: 0,
    notify_waiting: false,
    run_ticks: 0,
    stack_base: null_mut(),
    stack_len: 0,
    guard_len: 0,
    affinity: 0,
    on_core: NO_CORE,
    entry: None,
    arg: 0,
};

struct Shared<T>(UnsafeCell<T>);
// SAFETY: accessed only inside a kernel critical section (IRQs masked
// on this core, plus the big kernel lock on a multi-core image), or
// before init when nothing else is running.
unsafe impl<T> Sync for Shared<T> {}

static POOL: Shared<[Tcb; MAX_THREADS]> = Shared(UnsafeCell::new([FREE_TCB; MAX_THREADS]));

/// A generation per slot, bumped every time the slot is retired. A
/// filesystem handle (or anything owned by a thread) records its
/// owner's `(slot, generation)`; once the slot is freed the generation
/// moves on, so the handle can tell "my owner is still running" from
/// "the slot was reused by a different thread". Kept outside the `Tcb`
/// so recycling a slot to `FREE_TCB` cannot reset it.
static GEN: Shared<[u32; MAX_THREADS]> = Shared(UnsafeCell::new([0; MAX_THREADS]));

/// Bump a slot's generation on retirement.
///
/// # Safety
/// Caller holds the irq-off critical section.
#[inline]
unsafe fn bump_gen(i: usize) {
    let g = &mut (*GEN.0.get())[i];
    *g = g.wrapping_add(1);
}
/// Threads blocked in `join` on slot `i`. Kept beside the table rather
/// than inside `Tcb`, so a wait's condition can borrow the joinee's
/// entry mutably while the set it is parked on stays borrowed.
static JOIN_WAITERS: [WaitSet; MAX_THREADS] = [const { WaitSet::new() }; MAX_THREADS];
static ARCH: Shared<Option<ArchApi>> = Shared(UnsafeCell::new(None));

/// Cores one kernel image can schedule on. Single-core boards use
/// exactly index 0 and pay nothing for the rest.
pub const MAX_CORES: usize = 4;

/// Thread slot `c` is core `c`'s idle thread: a core always has
/// something runnable, and idle threads never migrate.
const fn idle_of(core: usize) -> usize {
    core
}

/// Slots in [`State::Ready`], one bit each. `pick` walks this rather
/// than the whole table, so thread-table size is not a per-dispatch
/// cost; scanning 16 slots in full costs roughly 500 cycles per
/// context switch on a 400 MHz Cortex-M7.
///
/// Every write goes through [`set_state`], [`set_state_in`] or
/// [`free_slot`], because a bit that drifts from the table is not a
/// slowdown but a fault: a missing bit strands a runnable thread
/// forever, a stale one dispatches a dead slot. [`ready_mask_sane`]
/// recomputes it from the table and suite case 109 checks it after
/// heavy churn.
static READY_MASK: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn mask_set(i: usize, ready: bool) {
    if ready {
        crate::rmw::or_usize(&READY_MASK, 1 << i, Ordering::Relaxed);
    } else {
        crate::rmw::and_usize(&READY_MASK, !(1 << i), Ordering::Relaxed);
    }
}

/// Change a slot's state, keeping [`READY_MASK`] in step.
///
/// # Safety
/// Caller holds the irq-off critical section.
#[inline]
unsafe fn set_state(i: usize, s: State) {
    (*POOL.0.get())[i].state = s;
    mask_set(i, matches!(s, State::Ready));
}

/// As [`set_state`], for callers that already hold the pool borrow.
#[inline]
fn set_state_in(pool: &mut [Tcb; MAX_THREADS], i: usize, s: State) {
    pool[i].state = s;
    mask_set(i, matches!(s, State::Ready));
}

/// Retire a slot back to [`FREE_TCB`], keeping the mask in step.
///
/// # Safety
/// Caller holds the irq-off critical section.
#[inline]
unsafe fn free_slot(i: usize) {
    (*POOL.0.get())[i] = FREE_TCB;
    mask_set(i, false);
    bump_gen(i);
}

/// Recompute the ready set from the table and compare: the mask is an
/// optimization, and an optimization that can silently disagree with
/// the thing it summarizes needs a way to be caught disagreeing.
pub fn ready_mask_sane() -> bool {
    with_irqs_off(|cs| {
        let pool = cs.pool_ref();
        let mut want = 0usize;
        for (i, t) in pool.iter().enumerate() {
            if matches!(t.state, State::Ready) {
                want |= 1 << i;
            }
        }
        want == READY_MASK.load(Ordering::Relaxed)
    })
}

static INITED: AtomicBool = AtomicBool::new(false);
static CORES: AtomicUsize = AtomicUsize::new(1);
static CURRENT: [AtomicUsize; MAX_CORES] = [const { AtomicUsize::new(0) }; MAX_CORES];
static PREV: [AtomicUsize; MAX_CORES] = [const { AtomicUsize::new(0) }; MAX_CORES];
static SWITCH_PENDING: [AtomicBool; MAX_CORES] = [const { AtomicBool::new(false) }; MAX_CORES];
static NEED_RESCHED: [AtomicBool; MAX_CORES] = [const { AtomicBool::new(false) }; MAX_CORES];

/// IRQ-dispatch nesting per core. The arch brackets its handler
/// dispatch with [`enter_irq`]/[`exit_irq`]; while non-zero, a
/// reschedule requested from handler context (a driver releasing a
/// semaphore from its ISR, the classic signal-from-interrupt) is
/// DEFERRED to [`maybe_preempt`] at the IRQ tail rather than switching
/// mid-handler. On a direct-switch arch an inline switch would abandon
/// the handler before it acknowledges the interrupt, leaving that
/// priority active and the line masked (review finding C3); the
/// deferred-switch arch (armv7em) is immune because its switch is
/// already a PendSV tail-chain, but the flag is cheap and uniform.
static IN_IRQ: [AtomicUsize; MAX_CORES] = [const { AtomicUsize::new(0) }; MAX_CORES];

/// Mark entry into IRQ-handler dispatch on this core.
pub fn enter_irq() {
    crate::rmw::add_usize(&IN_IRQ[core_id()], 1, Ordering::Relaxed);
}

/// Mark exit from IRQ-handler dispatch. Call BEFORE [`maybe_preempt`],
/// so the one intended switch at the IRQ tail is not itself deferred.
pub fn exit_irq() {
    crate::rmw::sub_usize(&IN_IRQ[core_id()], 1, Ordering::Relaxed);
}

/// Whether this core is currently running IRQ-handler code (used by
/// arch fault handlers to tell a thread fault from a fault inside an
/// interrupt, which cannot be recovered by killing a thread).
/// Whether the scheduler is running threads yet.
///
/// Before it is, there is nothing to block and no other thread to
/// interleave with, so code that would otherwise take a lock writes
/// straight out.
pub fn started() -> bool {
    INITED.load(Ordering::Acquire)
}

pub fn in_irq() -> bool {
    IN_IRQ[core_id()].load(Ordering::Relaxed) > 0
}

// ---- the big kernel lock ---------------------------------------------------
// One lock guards all scheduler and primitive state. It is RECURSIVE
// (the same critical section nests: unblock inside a queue operation
// inside a syscall) and it is HELD ACROSS CONTEXT SWITCHES: a thread
// that blocks hands the section to whoever runs next, and the depth
// belongs to the lock, not to a core, so a thread may release on a
// different core than it acquired. Uncontended on single-core boards,
// where it costs one atomic swap per critical section.

const NO_OWNER: usize = usize::MAX;
static LOCK_OWNER: AtomicUsize = AtomicUsize::new(NO_OWNER);
static LOCK_DEPTH: AtomicUsize = AtomicUsize::new(0);

/// Which core is executing this code.
pub fn core_id() -> usize {
    hot_core_id()
}

/// Contention evidence: sections entered, and how many of those had to
/// spin for the lock. Per-core queues are only worth their complexity
/// if this ratio is meaningful, so measure before believing.
static LOCK_ENTRIES: AtomicUsize = AtomicUsize::new(0);
static LOCK_SPINS: AtomicUsize = AtomicUsize::new(0);

/// `(critical sections entered, sections that had to wait)`.
pub fn lock_stats() -> (usize, usize) {
    (
        LOCK_ENTRIES.load(Ordering::Relaxed),
        LOCK_SPINS.load(Ordering::Relaxed),
    )
}

/// Cross-core kick, registered by the arch that has one. Without it a
/// core idling in `wfi` only learns about new work at its next timer
/// tick, which on a 100 Hz kernel is up to 10 ms after the fact.
static IPI: AtomicHook<fn(usize)> = AtomicHook::new();

pub fn set_ipi(f: fn(usize)) {
    IPI.set(f);
}

fn kick(core: usize) {
    if let Some(f) = IPI.get() {
        f(core);
    }
}

/// A thread just became runnable: if another core should take it (this
/// one is busy with something at least as urgent, or affinity forbids
/// it here), poke that core so it reschedules now rather than at its
/// next tick. Cheap and best-effort: a spurious kick costs one IPI.
///
/// # Safety
/// Caller holds the critical section.
pub(crate) unsafe fn kick_for(thread: usize) {
    let cores = core_count();
    if cores < 2 {
        return;
    }
    let pool = &*POOL.0.get();
    let t = &pool[thread];
    let me = core_id();
    for c in 0..cores {
        if c == me || (t.affinity != 0 && t.affinity & (1 << c) == 0) {
            continue;
        }
        // Kick a core that is idle, or running something less urgent.
        let cur = CURRENT[c].load(Ordering::Relaxed);
        if cur < cores || pool[cur].prio > t.prio {
            kick(c);
            return;
        }
    }
}

/// Whether this image schedules on more than one core. `CORES` is
/// written once in `init` and never again, so this is a plain relaxed
/// load on the hottest path in the kernel.
///
/// A single-core image takes no lock at all: with one core, masked
/// interrupts already are mutual exclusion, so the owner and depth
/// atomics are pure overhead. Unconditionally, they cost a 400 MHz
/// Cortex-M7 about 7 µs per context switch (4478 cycles to 7523).
///
/// Every lock path checks this same flag, so the lock is either fully
/// live or fully absent, never half.
#[inline]
fn smp_live() -> bool {
    CORES.load(Ordering::Relaxed) > 1
}

/// The gate. Callers that have already established `smp_live()` for
/// the whole section call the `_raw` forms directly, so a critical
/// section tests the flag once rather than once per lock operation:
/// testing it four times costs a 1.5 GHz Cortex-A55 111 ns per
/// section.
fn lock_acquire(me: usize) {
    if smp_live() {
        lock_acquire_raw(me);
    }
}

fn lock_acquire_raw(me: usize) {
    if LOCK_OWNER.load(Ordering::Relaxed) == me {
        crate::rmw::add_usize(&LOCK_DEPTH, 1, Ordering::Relaxed);
        return;
    }
    crate::rmw::add_usize(&LOCK_ENTRIES, 1, Ordering::Relaxed);
    let mut waited = false;
    while crate::rmw::compare_exchange_weak_usize(
        &LOCK_OWNER,
        NO_OWNER,
        me,
        Ordering::Acquire,
        Ordering::Relaxed,
    )
    .is_err()
    {
        waited = true;
        core::hint::spin_loop();
    }
    if waited {
        crate::rmw::add_usize(&LOCK_SPINS, 1, Ordering::Relaxed);
    }
    LOCK_DEPTH.store(1, Ordering::Relaxed);
}

fn lock_release() {
    if smp_live() {
        lock_release_raw();
    }
}

fn lock_release_raw() {
    if LOCK_DEPTH.load(Ordering::Relaxed) > 1 {
        crate::rmw::sub_usize(&LOCK_DEPTH, 1, Ordering::Relaxed);
    } else {
        LOCK_DEPTH.store(0, Ordering::Relaxed);
        LOCK_OWNER.store(NO_OWNER, Ordering::Release);
    }
}

/// After a context switch the section continues on THIS core, so the
/// lock's owner follows the execution, not the thread.
fn lock_reown(me: usize) {
    if !smp_live() {
        return;
    }
    LOCK_OWNER.store(me, Ordering::Relaxed);
}

/// The three hooks every critical section needs, lifted out of
/// `ArchApi` so entering one does not copy the whole struct (which is
/// eight function pointers wide, and showed up as real time on the
/// T3's critical-section benchmark).
static HOT_IRQ_SAVE: AtomicHook<fn() -> usize> = AtomicHook::new();
static HOT_IRQ_RESTORE: AtomicHook<fn(usize)> = AtomicHook::new();
static HOT_CORE_ID: AtomicHook<fn() -> usize> = AtomicHook::new();

#[inline(always)]
fn hot_core_id() -> usize {
    // A single-core image is always on core 0, so it never pays for
    // the indirect call to find that out.
    if !smp_live() {
        return 0;
    }
    hot_core_id_raw()
}

#[inline(always)]
fn hot_core_id_raw() -> usize {
    match HOT_CORE_ID.get() {
        None => 0,
        Some(f) => f().min(MAX_CORES - 1),
    }
}

fn arch() -> Option<ArchApi> {
    if INITED.load(Ordering::Acquire) {
        unsafe { *ARCH.0.get() }
    } else {
        None
    }
}

/// Adopt the boot context as the idle thread and capture the arch API.
/// Must run before interrupts are enabled.
pub fn init(api: ArchApi) {
    init_smp(api, 1)
}

/// Like [`init`], declaring how many cores this image will schedule on.
/// Slots `0..cores` become the per-core idle threads; core 0's is the
/// boot context, the others are adopted by [`secondary_start`].
pub fn init_smp(api: ArchApi, cores: usize) {
    let cores = cores.clamp(1, MAX_CORES);
    unsafe {
        *ARCH.0.get() = Some(api);
        let pool = &mut *POOL.0.get();
        for c in 0..cores {
            let i = idle_of(c);
            pool[i].name = "idle";
            set_state_in(pool, i, if c == 0 { State::Running } else { State::Ready });
            pool[i].prio = IDLE_PRIO;
            pool[i].base_prio = IDLE_PRIO;
            pool[i].affinity = 1 << c; // an idle thread never migrates
            pool[i].on_core = if c == 0 { 0 } else { NO_CORE };
            CURRENT[c].store(i, Ordering::Relaxed);
            PREV[c].store(i, Ordering::Relaxed);
        }
        pool[IDLE].on_core = 0;
    }
    HOT_IRQ_SAVE.set(api.irq_save);
    HOT_IRQ_RESTORE.set(api.irq_restore);
    HOT_CORE_ID.set(api.core_id);
    CORES.store(cores, Ordering::Release);
    INITED.store(true, Ordering::Release);
}

/// How many cores this image schedules on.
pub fn core_count() -> usize {
    CORES.load(Ordering::Acquire)
}

/// Run `f` as a kernel critical section: interrupts masked on this
/// core AND the big kernel lock held, so the section is exclusive
/// against every other core too. No-op wrapper before [`init`].
pub fn with_irqs_off<R>(f: impl FnOnce(&mut Cs) -> R) -> R {
    // The token stands for "this core holds the critical section"; the
    // pool accessors borrow from it, so a reference into the thread table
    // cannot outlive the section (see [`Cs`]).
    let mut cs = Cs(());
    // Both set together in `init_smp`; before that, run bare.
    let (Some(save), Some(restore)) = (HOT_IRQ_SAVE.get(), HOT_IRQ_RESTORE.get()) else {
        return f(&mut cs); // before `init`
    };
    let flags = save();
    // One flag test for the whole section. A single-core image takes
    // no lock and does not even pay for the indirect call that would
    // tell it which core it is on; a multi-core one goes straight to
    // the unchecked lock.
    if smp_live() {
        lock_acquire_raw(hot_core_id_raw());
        let r = f(&mut cs);
        lock_release_raw();
        restore(flags);
        return r;
    }
    let r = f(&mut cs);
    restore(flags);
    r
}

/// Proof that the caller is inside the kernel critical section: interrupts
/// masked on this core, and on an SMP image the big kernel lock held.
/// [`with_irqs_off`] mints one and lends it to the closure; the
/// thread-table accessors below borrow from it, so a `&mut Tcb` cannot
/// escape the section that makes touching the pool sound. The field is
/// private, so only this module (inside `with_irqs_off`) can mint one.
pub struct Cs(());

impl Cs {
    /// The whole thread table, mutably. The borrow ends with the token,
    /// hence with the critical section.
    #[inline]
    pub(crate) fn pool(&mut self) -> &mut [Tcb; MAX_THREADS] {
        // SAFETY: the token proves this core owns the pool for the
        // section; the returned borrow cannot outlive `self`.
        unsafe { &mut *POOL.0.get() }
    }

    /// The whole thread table, shared.
    #[inline]
    pub(crate) fn pool_ref(&self) -> &[Tcb; MAX_THREADS] {
        // SAFETY: as [`Cs::pool`], read-only.
        unsafe { &*POOL.0.get() }
    }

    /// One thread's control block, mutably.
    #[inline]
    pub(crate) fn tcb(&mut self, i: usize) -> &mut Tcb {
        &mut self.pool()[i]
    }

    /// One thread's control block, shared.
    #[inline]
    pub(crate) fn tcb_ref(&self, i: usize) -> &Tcb {
        &self.pool_ref()[i]
    }
}

// ---- crate-internal access for sync primitives (irq-off contract) ----------

/// # Safety
/// Caller must hold the irq-off critical section.
pub(crate) unsafe fn tcb(i: usize) -> &'static mut Tcb {
    &mut (*POOL.0.get())[i]
}

pub(crate) fn current_idx() -> usize {
    CURRENT[core_id()].load(Ordering::Relaxed)
}

/// The thread index running on `core` (its idle thread when nothing
/// else is).
pub(crate) fn current_idx_on(core: usize) -> usize {
    CURRENT[core.min(MAX_CORES - 1)].load(Ordering::Relaxed)
}

/// Mark the current thread Blocked and pick a successor. Deferred-switch
/// arches suspend only after the critical section ends; see the module
/// docs' blocking-loop contract.
///
/// # Safety
/// Caller must hold the irq-off critical section.
pub(crate) unsafe fn block_current() {
    set_state(current_idx(), State::Blocked);
    schedule_locked();
}

/// False until the boot context becomes the idle thread: spawns before
/// that must not reschedule (there is no valid thread context to switch
/// away from yet); spawns after it preempt like any other readying.
static LIVE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub(crate) fn set_live() {
    LIVE.store(true, Ordering::Release);
}

/// Make `i` runnable and reschedule if it now outranks the current thread.
///
/// # Safety
/// Caller must hold the irq-off critical section; `i` must be Blocked.
pub(crate) unsafe fn unblock(i: usize) {
    set_state(i, State::Ready);
    kick_for(i);
    schedule_locked();
}

/// Park the current thread on `set`: Blocked, with `deadline` recorded
/// for the tick when given, then pick a successor. The [`WaitSet`]
/// sets the bit; this records the back-pointer the tick and `kill`
/// follow. Deferred-switch arches return at once and suspend later.
///
/// # Safety
/// Caller must hold the irq-off critical section.
pub(crate) unsafe fn park_current(cs: &mut Cs, set: *const WaitSet, deadline: Option<u32>) {
    let me = current_idx();
    let pool = cs.pool();
    pool[me].waiting_on = set;
    pool[me].timed = deadline.is_some();
    if let Some(d) = deadline {
        pool[me].wake_at = d;
    }
    set_state_in(pool, me, State::Blocked);
    schedule_locked();
}

/// Make a parked thread runnable and forget what it waited on, kicking
/// another core if one should take it. No reschedule: the caller
/// decides whether this is the moment (see [`WaitSet::wake_all`]).
///
/// # Safety
/// Caller must hold the irq-off critical section; `i` must be Blocked.
pub(crate) unsafe fn ready(cs: &mut Cs, i: usize) {
    let pool = cs.pool();
    pool[i].waiting_on = core::ptr::null();
    pool[i].timed = false;
    set_state_in(pool, i, State::Ready);
    kick_for(i);
}

// ---- public API ------------------------------------------------------------

/// Name of the currently running thread (for fault reports).
pub fn current_name() -> &'static str {
    with_irqs_off(|cs| cs.tcb_ref(current_idx()).name)
}

/// True if the caller is the idle thread (which must never be killed).
pub fn current_is_idle() -> bool {
    current_idx() < core_count()
}

/// Effective priority of the calling thread (shows inheritance boosts).
pub fn current_prio() -> u8 {
    with_irqs_off(|cs| cs.tcb_ref(current_idx()).prio)
}

/// Create a thread; returns its id for [`join`]. `stack` must be
/// exclusively owned, live forever, and be generously sized (the whole
/// formatting machinery runs on it in debug builds).
///
/// # Safety
/// `stack`/`stack_len` must describe writable memory not used elsewhere.
pub unsafe fn spawn_raw(
    name: &'static str,
    entry: Entry,
    arg: usize,
    stack: *mut u8,
    stack_len: usize,
    prio: u8,
    affinity: u8,
) -> Result<ThreadId, SpawnError> {
    let api = arch().expect("sched::init before spawn");
    with_irqs_off(|cs| {
        let pool = cs.pool();
        // Slots below `cores` are the per-core idle threads.
        let first = core_count();
        let slot = (first..MAX_THREADS)
            .find(|&i| pool[i].state == State::Free)
            .ok_or(SpawnError::NoFreeSlot)?;
        let top = ((stack as usize + stack_len) & !15) as *mut u8;
        let guard_len = (api.protect_stack)(slot, stack, stack_len);
        pool[slot] = Tcb {
            name,
            sp: (api.init_stack)(top, thread_trampoline, slot),
            state: State::Ready,
            prio,
            base_prio: prio,
            affinity,
            on_core: NO_CORE,
            entry: Some(entry),
            arg,
            stack_base: stack,
            stack_len,
            guard_len,
            ..FREE_TCB
        };
        mask_set(slot, true); // the Tcb above is built Ready
        // Readying a thread is readying a thread: if it outranks the
        // caller it runs NOW, exactly as an unblock would arrange (the
        // suite's sched-preempt-on-spawn found the old lazy behavior on
        // every target). Boot-time spawns stay lazy: the first switch
        // belongs to the tick after the boot context becomes idle.
        if LIVE.load(Ordering::Acquire) {
            kick_for(slot);
            schedule_locked();
        }
        Ok(ThreadId(slot))
    })
}

/// True once `id`'s slot has been reaped (post-join) or never used,
/// i.e. the stack is certainly no longer referenced.
pub(crate) fn slot_is_free(id: usize) -> bool {
    if id >= MAX_THREADS {
        return false; // corrupted handle: never treat as reusable
    }
    with_irqs_off(|cs| cs.pool_ref()[id].state == State::Free)
}

/// Bytes at the base of every task stack covered by the hardware guard
/// (kept no-access; also skipped by watermark scans).
pub const STACK_GUARD: usize = 256;

/// Stack high-water mark for `id`: `(bytes_ever_used, total)`. Works by
/// scanning for the first non-zero byte from the bottom of the stack;
/// stacks start zeroed (static BSS), so untouched depth stays zero. The
/// scan runs without masking IRQs (read-only, approximate by nature).
/// Returns None for the idle thread (its boot stack isn't tracked) and
/// respawned slots may over-report (stacks aren't re-zeroed on reuse).
pub fn stack_usage(id: ThreadId) -> Option<(usize, usize)> {
    let (base, len, guard) = with_irqs_off(|cs| {
        let t = cs.tcb_ref(id.0);
        if t.state == State::Free || t.stack_base.is_null() {
            (core::ptr::null_mut(), 0, 0)
        } else {
            (t.stack_base, t.stack_len, t.guard_len)
        }
    });
    if base.is_null() {
        return None;
    }
    let mut first_used = len;
    // Never read the arch's no-access guard at the base: on aarch64 it
    // is a whole unmapped page, and a diagnostic read of it is a fault.
    for i in STACK_GUARD.max(guard)..len {
        if unsafe { core::ptr::read_volatile(base.add(i)) } != 0 {
            first_used = i;
            break;
        }
    }
    Some((len - first_used, len))
}

/// Forcibly terminate a thread. Refused for the idle thread, the caller,
/// a thread running on another core, and a mutex holder. A thread parked
/// on a primitive is removed from its [`WaitSet`] first, so the slot can
/// be recycled safely; if it had boosted a mutex owner's priority, the
/// boost stays until that owner's unlock recomputes it (the same
/// conservative rule as for a thread holding two mutexes). The slot is
/// reaped immediately; any joiners wake and observe it Free. Held locks
/// are NOT released; like any forced kill, use for runaway compute, not
/// for threads deep in kernel objects.
pub fn kill(id: ThreadId) -> Result<(), &'static str> {
    let r = kill_locked(id);
    if r.is_ok() {
        // Its devices and its memory go back with it, or an LED stays
        // taken by a thread that no longer exists.
        crate::dev::release_thread(id);
        crate::mem::release_thread(id);
    }
    r
}

fn kill_locked(id: ThreadId) -> Result<(), &'static str> {
    with_irqs_off(|cs| {
        let i = id.0;
        if i < core_count() {
            return Err("cannot kill the idle thread");
        }
        if i == current_idx() {
            return Err("cannot kill the calling thread");
        }
        let pool = cs.pool();
        match pool[i].state {
            State::Free | State::Exited => Err("no such thread"),
            State::Running => Err("running"),
            State::Ready | State::Sleeping | State::Blocked => {
                // A dead lock holder is worse than a leak: RawMutex
                // stores owner as slot+1, so once the slot recycles,
                // priority inheritance boosts the unrelated new
                // occupant and the mutex wedges.
                if pool[i].held_locks > 0 {
                    return Err("holds a mutex; refusing");
                }
                // Leave the set before the slot is recycled: a bit
                // pointing at a fresh occupant is the one thing a
                // WaitSet must never contain. (A `wait_notify` parker
                // has no set; `notify` checks for Free itself.)
                if let Some(set) = unsafe { pool[i].waiting_on.as_ref() } {
                    set.remove(i);
                }
                pool[i] = FREE_TCB;
                mask_set(i, false);
                // SAFETY: inside the critical section; GEN is a static
                // distinct from POOL, so this does not alias `pool`.
                unsafe { bump_gen(i) };
                JOIN_WAITERS[i].ready_all(cs);
                for c in 0..core_count() {
                    NEED_RESCHED[c].store(true, Ordering::Relaxed);
                }
                Ok(())
            }
        }
    })
}

/// The running thread's owner token: `(slot, generation)`. A resource
/// an app opens records this; [`owner_alive`] later tells whether that
/// exact thread still holds the slot, so a crashed, killed or exited
/// owner's resources can be reclaimed.
pub fn current_owner() -> (u32, u32) {
    with_irqs_off(|_| {
        let i = current_idx();
        // SAFETY: inside the critical section.
        let g = unsafe { (*GEN.0.get())[i] };
        (i as u32, g)
    })
}

/// Whether slot `index` still hosts the exact thread that recorded
/// generation `gen` and is running (not exited, killed or reused).
pub fn owner_alive(index: u32, gen: u32) -> bool {
    let i = index as usize;
    if i >= MAX_THREADS {
        return false;
    }
    with_irqs_off(|cs| {
        let live = matches!(
            cs.tcb(i).state,
            State::Ready | State::Running | State::Sleeping | State::Blocked
        );
        // SAFETY: inside the critical section.
        let g = unsafe { (*GEN.0.get())[i] };
        live && g == gen
    })
}

/// Visit every live thread (for diagnostics like a shell's `ps`). The
/// callback runs with IRQs masked: keep it short.
pub fn threads(mut f: impl FnMut(ThreadId, &'static str, thyra_api::ThreadState, u8, u8)) {
    use thyra_api::ThreadState;
    with_irqs_off(|cs| {
        let pool = cs.pool_ref();
        for (i, t) in pool.iter().enumerate() {
            let state = match t.state {
                State::Free => continue,
                State::Ready => ThreadState::Ready,
                State::Running => ThreadState::Running,
                State::Sleeping => ThreadState::Sleeping,
                State::Blocked => ThreadState::Blocked,
                State::Exited => ThreadState::Exited,
            };
            f(ThreadId(i), t.name, state, t.prio, t.base_prio);
        }
    });
}

/// Terminate the calling thread, waking any joiners. Called implicitly
/// when a task's entry function returns. Exiting while holding a mutex is
/// a bug (the boost chain would dangle); debug builds assert against it.
pub fn exit() -> ! {
    // Whatever this thread held (an LED, a button, a span of memory)
    // goes back first.
    let me = current();
    crate::dev::release_thread(me);
    crate::mem::release_thread(me);
    with_irqs_off(|cs| unsafe {
        let cur = current_idx();
        debug_assert!(cur >= core_count(), "an idle thread cannot exit");
        debug_assert!(cs.tcb(cur).held_locks == 0, "thread exited holding a mutex");
        set_state(cur, State::Exited);
        JOIN_WAITERS[cur].ready_all(cs);
        schedule_locked();
    });
    // Deferred-switch arches pass through here for a few instructions
    // until the pended switch fires; direct-switch arches never do.
    loop {
        core::hint::spin_loop();
    }
}

/// Kill the thread that just faulted and run someone else. Called from
/// an arch fault handler on a dedicated stack, so the dying thread's
/// own stack (which may be exactly what went wrong) is not touched:
/// its registers are abandoned with it, joiners wake, and the slot is
/// reapable. Never returns.
pub fn fault_exit_current() -> ! {
    let me = current();
    crate::dev::release_thread(me);
    crate::mem::release_thread(me);
    with_irqs_off(|cs| unsafe {
        let cur = current_idx();
        // A faulted thread may well have died holding a lock; the
        // system keeps running either way, which is the point.
        cs.tcb(cur).held_locks = 0;
        set_state(cur, State::Exited);
        JOIN_WAITERS[cur].ready_all(cs);
        schedule_locked();
    });
    // The switch above does not come back to this stack.
    loop {
        core::hint::spin_loop();
    }
}

/// Trampoline target for tasks whose entry function returned.
#[no_mangle]
pub extern "C" fn _thyra_task_exit() -> ! {
    exit()
}

/// Wait until thread `id` exits, then recycle its slot.
pub fn join(id: ThreadId) {
    let id = id.0;
    assert!(id >= core_count() && id < MAX_THREADS);
    JOIN_WAITERS[id].wait(None, |cs| match cs.tcb(id).state {
        State::Exited => {
            // SAFETY: inside the critical section.
            unsafe { free_slot(id) };
            Some(())
        }
        State::Free => Some(()), // already reaped (racing joiner)
        _ => None,
    });
}

/// Reap `id` if it has already exited (the tail of [`join`] without
/// the wait): true when the slot is recycled or was already free.
/// Disarm any stack guard covering `[addr, addr+len)`: memory that
/// changes owner (the loader's app blocks) must carry no guard armed
/// by whoever used it last.
pub fn unprotect_range(addr: usize, len: usize) {
    if let Some(api) = arch() {
        (api.unprotect_range)(addr, len);
    }
}

pub fn try_reap(id: ThreadId) -> bool {
    with_irqs_off(|cs| unsafe {
        match cs.tcb_ref(id.0).state {
            State::Exited => {
                (arch().unwrap().unprotect_stack)(id.0);
                free_slot(id.0);
                true
            }
            State::Free => true,
            _ => false,
        }
    })
}

/// Ticks thread `id` has been observed running (see `on_tick`'s
/// sampling); 0 for free slots. Consumers diff successive readings.
pub fn thread_cpu_ticks(id: ThreadId) -> u32 {
    with_irqs_off(|cs| {
        let t = cs.tcb_ref(id.0);
        if matches!(t.state, State::Free) { 0 } else { t.run_ticks }
    })
}

/// Ticks that found `core` idle, by the same sampling: the idle
/// fraction is this over `timer::ticks()`.
pub fn idle_cpu_ticks(core: usize) -> u32 {
    thread_cpu_ticks(ThreadId(idle_of(core)))
}

/// For the app loader: true when thread `id` no longer runs on a stack
/// inside `[base, base+len)`: it exited (reaped here), was killed, or
/// its slot was recycled by an unrelated thread. Judged by stack
/// ownership, not slot index, so tid reuse cannot confuse it.
pub fn app_thread_gone(id: ThreadId, base: usize, len: usize) -> bool {
    with_irqs_off(|cs| unsafe {
        let (state, stack_base) = {
            let t = cs.tcb_ref(id.0);
            (t.state, t.stack_base)
        };
        let inside = (stack_base as usize) >= base && (stack_base as usize) < base + len;
        match state {
            State::Free => true,
            State::Exited if inside => {
                (arch().unwrap().unprotect_stack)(id.0);
                free_slot(id.0);
                true
            }
            _ => !inside,
        }
    })
}

/// Block the calling thread for `nticks` timer ticks.
pub fn sleep(nticks: u32) {
    if nticks == 0 {
        return yield_now();
    }
    with_irqs_off(|cs| unsafe {
        let cur = current_idx();
        set_state(cur, State::Sleeping);
        cs.tcb(cur).wake_at = timer::ticks().wrapping_add(nticks);
        schedule_locked();
    });
}

/// Block until the absolute tick `deadline` (from [`timer::ticks`]);
/// returns immediately if it already passed. The primitive that makes
/// drift-free periodic scheduling possible; see [`timer::Periodic`].
pub fn sleep_until(deadline: u32) {
    with_irqs_off(|cs| unsafe {
        if timer::deadline_passed(deadline) {
            return; // already due
        }
        let cur = current_idx();
        set_state(cur, State::Sleeping);
        cs.tcb(cur).wake_at = deadline;
        schedule_locked();
    });
}

/// Block for (at least) `ms` milliseconds.
pub fn sleep_ms(ms: u32) {
    let ticks = ((ms as u64 * timer::TICK_HZ + 999) / 1000).max(1) as u32;
    sleep(ticks);
}

/// Block for (at least) `d`: `Duration`-friendly sugar over [`sleep_ms`].
pub fn sleep_for(d: core::time::Duration) {
    sleep_ms(d.as_millis().min(u32::MAX as u128) as u32);
}

/// The calling thread's id (usable with [`notify`], [`join`], `kill`).
pub fn current() -> ThreadId {
    ThreadId::from_index(with_irqs_off(|_| current_idx()))
}

/// OR `bits` into `id`'s notification word and wake it if it is
/// blocked in [`wait_notify`]. ISR-safe (the signal-from-interrupt
/// idiom, without even a semaphore object).
pub fn notify(id: ThreadId, bits: u32) {
    with_irqs_off(|cs| unsafe {
        let t = cs.tcb(id.index());
        if matches!(t.state, State::Free) {
            return;
        }
        t.notify_bits |= bits;
        if t.notify_waiting {
            t.notify_waiting = false;
            unblock(id.index());
        }
    });
}

/// Block until this thread's notification word is non-zero, then take
/// and clear it (clear-all-on-exit semantics).
pub fn wait_notify() -> u32 {
    loop {
        let taken = with_irqs_off(|cs| unsafe {
            let t = cs.tcb(current_idx());
            if t.notify_bits != 0 {
                let bits = t.notify_bits;
                t.notify_bits = 0;
                return Some(bits);
            }
            t.notify_waiting = true;
            block_current();
            None
        });
        if let Some(bits) = taken {
            return bits;
        }
    }
}

/// Non-blocking: take and clear the notification word (0 = nothing).
pub fn try_take_notify() -> u32 {
    with_irqs_off(|cs| {
        let t = cs.tcb(current_idx());
        let bits = t.notify_bits;
        t.notify_bits = 0;
        bits
    })
}

/// [`wait_notify`] with a deadline; `None` on timeout.
pub fn wait_notify_timeout(ticks: u32) -> Option<u32> {
    let deadline = crate::timer::ticks().wrapping_add(ticks);
    loop {
        let bits = try_take_notify();
        if bits != 0 {
            return Some(bits);
        }
        if crate::timer::deadline_passed(deadline) {
            return None;
        }
        sleep(1);
    }
}

/// Offer the CPU to an equal-or-higher-priority ready thread.
pub fn yield_now() {
    with_irqs_off(|_| unsafe { schedule_locked() });
}

/// Every thread starts here. A fresh thread inherits the kernel
/// critical section from the core that switched to it (the lock is
/// held across context switches), so the FIRST thing it must do is
/// hand that section back: otherwise the lock is never released and
/// every other core spins forever, which is exactly what a pinned
/// thread never being picked up looks like.
extern "C" fn thread_trampoline(slot: usize) {
    let (entry, arg) = unsafe {
        let t = tcb(slot);
        (t.entry, t.arg)
    };
    lock_reown(core_id());
    lock_release();
    // Only now is it safe to take interrupts: an IRQ landing between
    // the switch and the release above would find this core already
    // owning the lock, nest into it, and preempt-switch at depth 2
    // (seen as a rare suite panic on the T3 and QEMU SMP).
    (arch().unwrap().irq_unmask)();
    if let Some(e) = entry {
        e(arg);
    }
    exit()
}

/// Which core thread `id` is running on, or `None` when it is not
/// running right now. Evidence for `ps` on SMP images.
pub fn thread_core(id: ThreadId) -> Option<usize> {
    with_irqs_off(|cs| {
        let t = cs.tcb_ref(id.0);
        (t.state == State::Running && t.on_core != NO_CORE).then_some(t.on_core as usize)
    })
}

/// Restrict a thread to a set of cores (bit per core; 0 = anywhere).
/// Prefer passing the mask to `spawn_raw`, which sets it inside the
/// spawn's own critical section, so a pinned thread is never briefly
/// runnable anywhere. This after-the-fact form is for a running thread
/// re-pinning itself.
pub fn set_affinity(id: ThreadId, mask: u8) {
    with_irqs_off(|cs| cs.tcb(id.0).affinity = mask);
}

/// A secondary core joins the scheduler: it adopts its own idle thread
/// as the running context, after which the caller enables interrupts
/// and idles. Its timer IRQ then preempts it into whatever work
/// affinity allows.
///
/// # Safety
/// Call once per core, from that core, after its MMU/vectors/IRQ
/// controller are up and before it enables interrupts.
pub unsafe fn secondary_start(core: usize) {
    let core = core.min(MAX_CORES - 1);
    let i = idle_of(core);
    lock_acquire(core);
    let pool = &mut *POOL.0.get();
    set_state_in(pool, i, State::Running);
    pool[i].on_core = core as u8;
    CURRENT[core].store(i, Ordering::Relaxed);
    PREV[core].store(i, Ordering::Relaxed);
    lock_release();
}

/// Timer-tick hook (IRQ context): wake due sleepers, request time slicing.
pub fn on_tick(now: u32) {
    if !INITED.load(Ordering::Acquire) {
        return;
    }
    // IRQs are already masked (we ARE the IRQ), but on SMP the pool
    // needs the big kernel lock too: another core inside a critical
    // section may be freeing or building the very slot this walk is
    // about to wake, and a tick re-readying a half-freed slot hands
    // `pick` a null stack pointer. (The review's finding C1: every
    // other pool mutation takes the lock; the tick must as well.)
    let me = core_id();
    lock_acquire(me);
    unsafe {
        let pool = &mut *POOL.0.get();
        // CPU accounting by sampling: whoever the tick interrupted was
        // running. Coarse (tick-resolution) and exactly what `top`
        // needs for percentages.
        for c in 0..core_count() {
            let i = current_idx_on(c);
            pool[i].run_ticks = pool[i].run_ticks.wrapping_add(1);
        }
        let mut woke = None;
        for (i, t) in pool.iter_mut().enumerate() {
            let due = match t.state {
                State::Sleeping => true,
                State::Blocked => t.timed,
                _ => false,
            };
            if due && timer::reached(now, t.wake_at) {
                // A timed waiter leaves its set here, so the set never
                // names a Ready thread; its next pass reports the
                // timeout unless the condition came true meanwhile.
                if let Some(set) = t.waiting_on.as_ref() {
                    set.remove(i);
                }
                t.waiting_on = core::ptr::null();
                t.timed = false;
                t.state = State::Ready;
                mask_set(i, true);
                woke = Some(i);
            }
        }
        // Sleepers wake on core 0's tick; the core that should run one
        // may be idle right now, and its own tick is up to a period
        // away.
        if let Some(i) = woke {
            kick_for(i);
        }
    }
    lock_release();
    for c in 0..core_count() {
        NEED_RESCHED[c].store(true, Ordering::Relaxed);
    }
}

/// Called by the arch at the tail of every IRQ (after EOI/re-arm), with
/// interrupts still masked: perform any reschedule the tick requested.
pub fn maybe_preempt() {
    if !INITED.load(Ordering::Acquire) {
        return;
    }
    let me = core_id();
    // An idle core always looks for work: its own timer IRQ is the only
    // thing that wakes it, and the flag may have been consumed by the
    // core that set it.
    let idle_here = current_idx_on(me) < core_count();
    if crate::rmw::swap_bool(&NEED_RESCHED[me], false, Ordering::Relaxed) || idle_here {
        // The switch itself must be exclusive against the other cores,
        // and IRQs are already masked in this context.
        lock_acquire(me);
        unsafe { schedule_locked() };
        lock_release();
    }
}

/// Deferred-switch (PendSV) callback: the exception hands in the live
/// stack pointer and receives the one to resume. Runs with IRQs masked.
pub fn pendsv_swap(cur_sp: *mut u8) -> *mut u8 {
    let me = core_id();
    unsafe {
        let pool = &mut *POOL.0.get();
        pool[PREV[me].load(Ordering::Relaxed)].sp = cur_sp;
        SWITCH_PENDING[me].store(false, Ordering::Relaxed);
        pool[CURRENT[me].load(Ordering::Relaxed)].sp
    }
}

/// The base of the thread the last [`pendsv_swap`] switched to, for
/// architectures that arm a hardware stack limit per switch (ARMv8-M's
/// MSPLIM). Unlike an MPU guard there is no region budget, so every
/// thread is covered, not just the first few slots.
pub fn current_stack_base() -> usize {
    let me = core_id();
    unsafe {
        let pool = &*POOL.0.get();
        pool[CURRENT[me].load(Ordering::Relaxed)].stack_base as usize
    }
}

/// Pick the highest-priority runnable thread, scanning from CURRENT+1 so
/// priority ties rotate round-robin. The idle thread is always runnable.
unsafe fn pick(pool: &[Tcb; MAX_THREADS], cur: usize, core: usize) -> usize {
    let mut best = idle_of(core);
    let mut best_prio = u16::MAX;

    // The candidates are the Ready slots, plus the current thread if
    // it is still Running: it stays in the running to keep its slice,
    // which is what lets an unchanged decision return `cur`. A thread
    // Running on ANOTHER core is deliberately absent, and that is what
    // makes one shared ready set safe for every core to scan.
    let mut cand = READY_MASK.load(Ordering::Relaxed);
    if matches!(pool[cur].state, State::Running) {
        cand |= 1 << cur;
    }

    // Rotate so the walk starts just after `cur`. The old full-table
    // scan got round-robin among equal priorities for free by counting
    // from `cur + 1`; iterating set bits ascending would instead always
    // favour low slot numbers and starve the others.
    let start = (cur + 1) % MAX_THREADS;
    const SLOTS: usize = (1 << MAX_THREADS) - 1;
    let mut rot = ((cand >> start) | (cand << (MAX_THREADS - start))) & SLOTS;

    while rot != 0 {
        let bit = rot.trailing_zeros() as usize;
        rot &= rot - 1; // clear the lowest set bit
        let i = (bit + start) % MAX_THREADS;
        let t = &pool[i];
        // Affinity: 0 means "anywhere".
        if t.affinity != 0 && t.affinity & (1 << core) == 0 {
            continue;
        }
        if (t.prio as u16) < best_prio {
            best = i;
            best_prio = t.prio as u16;
        }
    }
    best
}

/// Core dispatch; IRQs must be masked.
pub(crate) unsafe fn schedule_locked() {
    // By reference, never by value: `ArchApi` is nine function
    // pointers, and copying it on every dispatch showed up as real
    // time in the context-switch benchmark. `ARCH` is written once in
    // `init` and read-only afterwards.
    let api = (*ARCH.0.get()).as_ref().unwrap();
    let me = hot_core_id().min(MAX_CORES - 1);
    // A reschedule requested from inside IRQ dispatch on a direct-switch
    // arch must not switch here: it would leave the interrupt
    // unacknowledged (review C3). Defer to `maybe_preempt` at the IRQ
    // tail, which runs once dispatch has EOI'd. The deferred-switch arch
    // pends PendSV instead, which already tail-chains correctly, so it
    // is exempt.
    if !api.deferred_switch && IN_IRQ[me].load(Ordering::Relaxed) > 0 {
        NEED_RESCHED[me].store(true, Ordering::Relaxed);
        return;
    }
    let pool = &mut *POOL.0.get();
    let cur = CURRENT[me].load(Ordering::Relaxed);
    let next = pick(pool, cur, me);
    if next == cur {
        return;
    }
    if pool[cur].state == State::Running {
        set_state_in(pool, cur, State::Ready);
        pool[cur].on_core = NO_CORE;
    }
    set_state_in(pool, next, State::Running);
    pool[next].on_core = me as u8;

    if api.deferred_switch {
        // PREV must keep naming the thread whose registers are still live
        // if a second reschedule lands before PendSV runs.
        if !crate::rmw::swap_bool(&SWITCH_PENDING[me], true, Ordering::Relaxed) {
            PREV[me].store(cur, Ordering::Relaxed);
        }
        CURRENT[me].store(next, Ordering::Relaxed);
        (api.context_switch)(null_mut(), null_mut()); // just pends
    } else {
        PREV[me].store(cur, Ordering::Relaxed);
        CURRENT[me].store(next, Ordering::Relaxed);
        let save = &mut pool[cur].sp as *mut *mut u8;
        // The hand-the-section-over model is only coherent when a
        // blocking switch happens at nesting depth exactly 1: the
        // resumed side releases once, and a deeper caller would then
        // release a section another core already entered. All current
        // callers satisfy this; the assert keeps it that way.
        debug_assert!(
            !smp_live() || LOCK_DEPTH.load(Ordering::Relaxed) == 1,
            "context switch inside a nested critical section \
             (depth {}, core {}, cur '{}' -> next '{}')",
            LOCK_DEPTH.load(Ordering::Relaxed),
            me,
            pool[cur].name,
            pool[next].name,
        );
        (api.context_switch)(save, pool[next].sp);
        // Resumed (possibly on another core): the critical section
        // travels with execution, so the lock's owner follows.
        lock_reown(hot_core_id().min(MAX_CORES - 1));
        // ...much later, this thread is switched back to and resumes here.
    }
}

// ---- host-test seam --------------------------------------------------------
// The scheduler's state is process-global statics, so host tests need a
// way to start each case from a known table and to speak as a chosen
// thread. Both live here, next to the statics they touch, and compile
// only under `cfg(test)`. Nothing in the module above knows they exist.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// Forget every thread and every per-core flag, then bring the
    /// scheduler up again single-core on `api` with the boot context
    /// already idle and spawns live (as they are once `kmain` hands
    /// over), so a test's first spawn preempts like a runtime one.
    pub(crate) fn reset(api: ArchApi) {
        unsafe {
            *POOL.0.get() = [FREE_TCB; MAX_THREADS];
            *ARCH.0.get() = None;
        }
        READY_MASK.store(0, Ordering::Relaxed);
        INITED.store(false, Ordering::Relaxed);
        CORES.store(1, Ordering::Relaxed);
        for c in 0..MAX_CORES {
            CURRENT[c].store(0, Ordering::Relaxed);
            PREV[c].store(0, Ordering::Relaxed);
            SWITCH_PENDING[c].store(false, Ordering::Relaxed);
            NEED_RESCHED[c].store(false, Ordering::Relaxed);
            IN_IRQ[c].store(0, Ordering::Relaxed);
        }
        LOCK_OWNER.store(NO_OWNER, Ordering::Relaxed);
        LOCK_DEPTH.store(0, Ordering::Relaxed);
        LOCK_ENTRIES.store(0, Ordering::Relaxed);
        LOCK_SPINS.store(0, Ordering::Relaxed);
        LIVE.store(false, Ordering::Relaxed);
        for set in JOIN_WAITERS.iter() {
            for i in 0..MAX_THREADS {
                set.remove(i);
            }
        }
        init_smp(api, 1);
        set_live();
    }

    /// Make `slot` the running thread on core 0 without a switch: the
    /// host never swaps stacks, so a test that wants to act as a given
    /// thread says so. The previous thread goes back to Ready if it was
    /// Running; any pended deferred switch is forgotten.
    pub(crate) fn set_current(slot: usize) {
        with_irqs_off(|cs| {
            let cur = CURRENT[0].load(Ordering::Relaxed);
            let pool = cs.pool();
            if cur != slot && pool[cur].state == State::Running {
                set_state_in(pool, cur, State::Ready);
                pool[cur].on_core = NO_CORE;
            }
            set_state_in(pool, slot, State::Running);
            pool[slot].on_core = 0;
            CURRENT[0].store(slot, Ordering::Relaxed);
            PREV[0].store(slot, Ordering::Relaxed);
            SWITCH_PENDING[0].store(false, Ordering::Relaxed);
        });
    }

    /// Put `slot` into `s` directly, mask kept in step. For states a
    /// host test cannot reach through the public interface (a thread
    /// cannot `exit` on the host: it never runs).
    pub(crate) fn force_state(slot: usize, s: State) {
        with_irqs_off(|cs| set_state_in(cs.pool(), slot, s));
    }

    pub(crate) fn state_of(slot: usize) -> State {
        with_irqs_off(|cs| cs.tcb_ref(slot).state)
    }

    /// The set `join(slot)` parks on.
    pub(crate) fn join_set(slot: usize) -> &'static WaitSet {
        &JOIN_WAITERS[slot]
    }
}
