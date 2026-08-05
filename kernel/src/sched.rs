//! Preemptive fixed-priority scheduler with round-robin time slicing,
//! sleep queues, and thread lifecycle (spawn/exit/join).
//!
//! Single-core for now: every mutation happens with interrupts disabled,
//! which is the only lock this scheduler needs until SMP (M5).
//!
//! Two switch models, chosen by the arch via `BootInfo::deferred_switch`:
//!
//! - **Direct** (aarch64, riscv64): `context_switch` swaps stacks right
//!   there, in thread context or from the tail of the IRQ handler.
//! - **Deferred** (armv7em): `context_switch` only pends PendSV; the swap
//!   runs when the exception fires, asking [`pendsv_swap`] for the stacks.
//!   Coalescing rule: if several reschedules happen before the swap, PREV
//!   keeps pointing at the thread whose registers are still live.
//!
//! **Blocking-loop contract** (because of the deferred model): after
//! marking the current thread non-runnable and calling the scheduler, code
//! must LEAVE the irq-off section and retry its condition in a fresh one;
//! on a deferred arch the suspend only happens once interrupts re-enable.
//! See [`sleep`], [`join`], and the loops in [`crate::sync`].

use core::cell::UnsafeCell;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::sync::RawMutex;
use crate::timer;

pub const MAX_THREADS: usize = 12;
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
    /// Arm a hardware no-access guard at a task stack's base (MPU on
    /// Cortex-M; no-op until MMU support on the A-class/RISC-V ports).
    pub protect_stack: fn(slot: usize, base: *mut u8),
    /// Disarm slot's stack guard: a freed slot's memory may be reused
    /// for anything (the app pool hands blocks back), and a stale
    /// guard over it faults innocent threads. Found on the XMC: the
    /// suite's second loader round hit round one's leftover guard.
    pub unprotect_stack: fn(slot: usize),
    /// Disarm any stack guard inside a memory range whose ownership is
    /// changing (see [`unprotect_range`]).
    pub unprotect_range: fn(addr: usize, len: usize),
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum State {
    Free,
    Ready,
    Running,
    Sleeping,
    /// Waiting on a mutex/semaphore/join; woken explicitly, never by time.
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
    /// Bitmask of threads blocked in `join` on this one.
    pub(crate) join_waiters: u32,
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
}

const FREE_TCB: Tcb = Tcb {
    name: "",
    sp: null_mut(),
    state: State::Free,
    prio: IDLE_PRIO,
    base_prio: IDLE_PRIO,
    wake_at: 0,
    blocked_on: core::ptr::null(),
    held_locks: 0,
    join_waiters: 0,
    notify_bits: 0,
    notify_waiting: false,
    run_ticks: 0,
    stack_base: null_mut(),
    stack_len: 0,
};

struct Shared<T>(UnsafeCell<T>);
// SAFETY: single core; accessed only with IRQs disabled (or pre-init).
unsafe impl<T> Sync for Shared<T> {}

static POOL: Shared<[Tcb; MAX_THREADS]> = Shared(UnsafeCell::new([FREE_TCB; MAX_THREADS]));
static ARCH: Shared<Option<ArchApi>> = Shared(UnsafeCell::new(None));

static INITED: AtomicBool = AtomicBool::new(false);
static CURRENT: AtomicUsize = AtomicUsize::new(IDLE);
static PREV: AtomicUsize = AtomicUsize::new(IDLE);
static SWITCH_PENDING: AtomicBool = AtomicBool::new(false);
static NEED_RESCHED: AtomicBool = AtomicBool::new(false);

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
    unsafe {
        *ARCH.0.get() = Some(api);
        let pool = &mut *POOL.0.get();
        pool[IDLE].name = "idle";
        pool[IDLE].state = State::Running;
        pool[IDLE].prio = IDLE_PRIO;
        pool[IDLE].base_prio = IDLE_PRIO;
    }
    INITED.store(true, Ordering::Release);
}

/// Run `f` with interrupts disabled (no-op wrapper before [`init`]).
pub fn with_irqs_off<R>(f: impl FnOnce() -> R) -> R {
    match arch() {
        Some(a) => {
            let flags = (a.irq_save)();
            let r = f();
            (a.irq_restore)(flags);
            r
        }
        None => f(),
    }
}

// ---- crate-internal access for sync primitives (irq-off contract) ----------

/// # Safety
/// Caller must hold the irq-off critical section.
pub(crate) unsafe fn tcb(i: usize) -> &'static mut Tcb {
    &mut (*POOL.0.get())[i]
}

pub(crate) fn current_idx() -> usize {
    CURRENT.load(Ordering::Relaxed)
}

/// Mark the current thread Blocked and pick a successor. Deferred-switch
/// arches suspend only after the critical section ends; see the module
/// docs' blocking-loop contract.
///
/// # Safety
/// Caller must hold the irq-off critical section.
pub(crate) unsafe fn block_current() {
    tcb(current_idx()).state = State::Blocked;
    schedule_locked();
}

/// Make `i` runnable and reschedule if it now outranks the current thread.
///
/// # Safety
/// Caller must hold the irq-off critical section; `i` must be Blocked.
/// False until the boot context becomes the idle thread: spawns before
/// that must not reschedule (there is no valid thread context to switch
/// away from yet); spawns after it preempt like any other readying.
static LIVE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub(crate) fn set_live() {
    LIVE.store(true, Ordering::Release);
}

pub(crate) unsafe fn unblock(i: usize) {
    tcb(i).state = State::Ready;
    schedule_locked();
}

// ---- public API ------------------------------------------------------------

/// Name of the currently running thread (for fault reports).
pub fn current_name() -> &'static str {
    with_irqs_off(|| unsafe { tcb(current_idx()).name })
}

/// True if the caller is the idle thread (which must never be killed).
pub fn current_is_idle() -> bool {
    current_idx() == 0
}

/// Effective priority of the calling thread (shows inheritance boosts).
pub fn current_prio() -> u8 {
    with_irqs_off(|| unsafe { tcb(current_idx()).prio })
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
) -> Result<ThreadId, SpawnError> {
    let api = arch().expect("sched::init before spawn");
    with_irqs_off(|| {
        let pool = &mut *POOL.0.get();
        let slot = (1..MAX_THREADS)
            .find(|&i| pool[i].state == State::Free)
            .ok_or(SpawnError::NoFreeSlot)?;
        let top = ((stack as usize + stack_len) & !15) as *mut u8;
        (api.protect_stack)(slot, stack);
        pool[slot] = Tcb {
            name,
            sp: (api.init_stack)(top, entry, arg),
            state: State::Ready,
            prio,
            base_prio: prio,
            stack_base: stack,
            stack_len,
            ..FREE_TCB
        };
        // Readying a thread is readying a thread: if it outranks the
        // caller it runs NOW, exactly as an unblock would arrange (the
        // suite's sched-preempt-on-spawn found the old lazy behavior on
        // every target). Boot-time spawns stay lazy: the first switch
        // belongs to the tick after the boot context becomes idle.
        if LIVE.load(Ordering::Acquire) {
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
    with_irqs_off(|| unsafe { (*POOL.0.get())[id].state == State::Free })
}

/// Stack high-water mark for `id`: `(bytes_ever_used, total)`. Works by
/// scanning for the first non-zero byte from the bottom of the stack;
/// stacks start zeroed (static BSS), so untouched depth stays zero. The
/// scan runs without masking IRQs (read-only, approximate by nature).
/// Returns None for the idle thread (its boot stack isn't tracked) and
/// respawned slots may over-report (stacks aren't re-zeroed on reuse).
/// Bytes at the base of every task stack covered by the hardware guard
/// (kept no-access; also skipped by watermark scans).
pub const STACK_GUARD: usize = 256;

pub fn stack_usage(id: ThreadId) -> Option<(usize, usize)> {
    let (base, len) = with_irqs_off(|| unsafe {
        let t = &(*POOL.0.get())[id.0];
        if t.state == State::Free || t.stack_base.is_null() {
            (core::ptr::null_mut(), 0)
        } else {
            (t.stack_base, t.stack_len)
        }
    });
    if base.is_null() {
        return None;
    }
    let mut first_used = len;
    for i in STACK_GUARD..len {
        if unsafe { core::ptr::read_volatile(base.add(i)) } != 0 {
            first_used = i;
            break;
        }
    }
    Some((len - first_used, len))
}

/// Forcibly terminate a thread. Refused for the idle thread, the caller,
/// and threads blocked on a resource (their wait-queue membership would
/// dangle). The slot is reaped immediately; any joiners wake and observe
/// it Free. Held locks are NOT released; like any forced kill, use for
/// runaway compute, not for threads deep in kernel objects.
pub fn kill(id: ThreadId) -> Result<(), &'static str> {
    with_irqs_off(|| unsafe {
        let i = id.0;
        if i == IDLE {
            return Err("cannot kill the idle thread");
        }
        if i == current_idx() {
            return Err("cannot kill the calling thread");
        }
        let pool = &mut *POOL.0.get();
        match pool[i].state {
            State::Free | State::Exited => Err("no such thread"),
            State::Blocked => Err("blocked on a resource; refusing"),
            State::Running => Err("running"),
            State::Ready | State::Sleeping => {
                debug_assert!(pool[i].held_locks == 0 || pool[i].state == State::Ready);
                let joiners = pool[i].join_waiters;
                pool[i] = FREE_TCB;
                for j in 0..MAX_THREADS {
                    if joiners & (1 << j) != 0 {
                        pool[j].state = State::Ready;
                    }
                }
                NEED_RESCHED.store(true, Ordering::Relaxed);
                Ok(())
            }
        }
    })
}

/// Visit every live thread (for diagnostics like a shell's `ps`). The
/// callback runs with IRQs masked: keep it short.
pub fn threads(mut f: impl FnMut(ThreadId, &'static str, &'static str, u8, u8)) {
    with_irqs_off(|| unsafe {
        let pool = &*POOL.0.get();
        for (i, t) in pool.iter().enumerate() {
            let state = match t.state {
                State::Free => continue,
                State::Ready => "ready",
                State::Running => "running",
                State::Sleeping => "sleeping",
                State::Blocked => "blocked",
                State::Exited => "exited",
            };
            f(ThreadId(i), t.name, state, t.prio, t.base_prio);
        }
    });
}

/// Terminate the calling thread, waking any joiners. Called implicitly
/// when a task's entry function returns. Exiting while holding a mutex is
/// a bug (the boost chain would dangle); debug builds assert against it.
pub fn exit() -> ! {
    with_irqs_off(|| unsafe {
        let cur = current_idx();
        debug_assert!(cur != IDLE, "the idle thread cannot exit");
        debug_assert!(tcb(cur).held_locks == 0, "thread exited holding a mutex");
        let joiners = tcb(cur).join_waiters;
        tcb(cur).join_waiters = 0;
        for i in 0..MAX_THREADS {
            if joiners & (1 << i) != 0 {
                tcb(i).state = State::Ready;
            }
        }
        tcb(cur).state = State::Exited;
        schedule_locked();
    });
    // Deferred-switch arches pass through here for a few instructions
    // until the pended switch fires; direct-switch arches never do.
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
    assert!(id != IDLE && id < MAX_THREADS);
    loop {
        let done = with_irqs_off(|| unsafe {
            match tcb(id).state {
                State::Exited => {
                    *tcb(id) = FREE_TCB;
                    true
                }
                State::Free => true, // already reaped (racing joiner)
                _ => {
                    tcb(id).join_waiters |= 1 << current_idx();
                    block_current();
                    false
                }
            }
        });
        if done {
            return;
        }
        // Retry outside the critical section: on deferred-switch arches
        // the suspend happens here, at irq re-enable.
    }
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
    with_irqs_off(|| unsafe {
        match tcb(id.0).state {
            State::Exited => {
                (arch().unwrap().unprotect_stack)(id.0);
                *tcb(id.0) = FREE_TCB;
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
    with_irqs_off(|| unsafe {
        let t = tcb(id.0);
        if matches!(t.state, State::Free) { 0 } else { t.run_ticks }
    })
}

/// For the app loader: true when thread `id` no longer runs on a stack
/// inside `[base, base+len)`: it exited (reaped here), was killed, or
/// its slot was recycled by an unrelated thread. Judged by stack
/// ownership, not slot index, so tid reuse cannot confuse it.
pub fn app_thread_gone(id: ThreadId, base: usize, len: usize) -> bool {
    with_irqs_off(|| unsafe {
        let t = tcb(id.0);
        let inside = (t.stack_base as usize) >= base && (t.stack_base as usize) < base + len;
        match t.state {
            State::Free => true,
            State::Exited if inside => {
                (arch().unwrap().unprotect_stack)(id.0);
                *tcb(id.0) = FREE_TCB;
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
    with_irqs_off(|| unsafe {
        let cur = current_idx();
        tcb(cur).state = State::Sleeping;
        tcb(cur).wake_at = timer::ticks().wrapping_add(nticks);
        schedule_locked();
    });
}

/// Block until the absolute tick `deadline` (from [`timer::ticks`]);
/// returns immediately if it already passed. The primitive that makes
/// drift-free periodic scheduling possible; see [`timer::Periodic`].
pub fn sleep_until(deadline: u32) {
    with_irqs_off(|| unsafe {
        if timer::ticks().wrapping_sub(deadline) as i32 >= 0 {
            return; // already due
        }
        let cur = current_idx();
        tcb(cur).state = State::Sleeping;
        tcb(cur).wake_at = deadline;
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

/// Offer the CPU to an equal-or-higher-priority ready thread.
/// The calling thread's id (usable with [`notify`], [`join`], `kill`).
pub fn current() -> ThreadId {
    ThreadId::from_index(with_irqs_off(current_idx))
}

/// OR `bits` into `id`'s notification word and wake it if it is
/// blocked in [`wait_notify`]. ISR-safe (the signal-from-interrupt
/// idiom, without even a semaphore object).
pub fn notify(id: ThreadId, bits: u32) {
    with_irqs_off(|| unsafe {
        let t = tcb(id.index());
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
        let taken = with_irqs_off(|| unsafe {
            let t = tcb(current_idx());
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
    with_irqs_off(|| unsafe {
        let t = tcb(current_idx());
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
        if crate::timer::ticks().wrapping_sub(deadline) as i32 >= 0 {
            return None;
        }
        sleep(1);
    }
}

pub fn yield_now() {
    with_irqs_off(|| unsafe { schedule_locked() });
}

/// Timer-tick hook (IRQ context): wake due sleepers, request time slicing.
pub fn on_tick(now: u32) {
    if !INITED.load(Ordering::Acquire) {
        return;
    }
    unsafe {
        let pool = &mut *POOL.0.get();
        // CPU accounting by sampling: whoever the tick interrupted was
        // running. Coarse (tick-resolution) and exactly what `top`
        // needs for percentages.
        pool[current_idx()].run_ticks = pool[current_idx()].run_ticks.wrapping_add(1);
        for t in pool.iter_mut() {
            if t.state == State::Sleeping && now.wrapping_sub(t.wake_at) as i32 >= 0 {
                t.state = State::Ready;
            }
        }
    }
    NEED_RESCHED.store(true, Ordering::Relaxed);
}

/// Called by the arch at the tail of every IRQ (after EOI/re-arm), with
/// interrupts still masked: perform any reschedule the tick requested.
pub fn maybe_preempt() {
    if INITED.load(Ordering::Acquire) && NEED_RESCHED.swap(false, Ordering::Relaxed) {
        unsafe { schedule_locked() }
    }
}

/// Deferred-switch (PendSV) callback: the exception hands in the live
/// stack pointer and receives the one to resume. Runs with IRQs masked.
pub fn pendsv_swap(cur_sp: *mut u8) -> *mut u8 {
    unsafe {
        let pool = &mut *POOL.0.get();
        pool[PREV.load(Ordering::Relaxed)].sp = cur_sp;
        SWITCH_PENDING.store(false, Ordering::Relaxed);
        pool[CURRENT.load(Ordering::Relaxed)].sp
    }
}

/// Pick the highest-priority runnable thread, scanning from CURRENT+1 so
/// priority ties rotate round-robin. The idle thread is always runnable.
unsafe fn pick(pool: &[Tcb; MAX_THREADS], cur: usize) -> usize {
    let mut best = IDLE;
    let mut best_prio = u16::MAX;
    for off in 1..=MAX_THREADS {
        let i = (cur + off) % MAX_THREADS;
        let runnable = match pool[i].state {
            State::Ready => true,
            State::Running => i == cur,
            _ => false,
        };
        if runnable && (pool[i].prio as u16) < best_prio {
            best = i;
            best_prio = pool[i].prio as u16;
        }
    }
    best
}

/// Core dispatch; IRQs must be masked.
pub(crate) unsafe fn schedule_locked() {
    let api = (*ARCH.0.get()).unwrap();
    let pool = &mut *POOL.0.get();
    let cur = CURRENT.load(Ordering::Relaxed);
    let next = pick(pool, cur);
    if next == cur {
        return;
    }
    if pool[cur].state == State::Running {
        pool[cur].state = State::Ready;
    }
    pool[next].state = State::Running;

    if api.deferred_switch {
        // PREV must keep naming the thread whose registers are still live
        // if a second reschedule lands before PendSV runs.
        if !SWITCH_PENDING.swap(true, Ordering::Relaxed) {
            PREV.store(cur, Ordering::Relaxed);
        }
        CURRENT.store(next, Ordering::Relaxed);
        (api.context_switch)(null_mut(), null_mut()); // just pends
    } else {
        PREV.store(cur, Ordering::Relaxed);
        CURRENT.store(next, Ordering::Relaxed);
        let save = &mut pool[cur].sp as *mut *mut u8;
        (api.context_switch)(save, pool[next].sp);
        // ...much later, this thread is switched back to and resumes here.
    }
}
