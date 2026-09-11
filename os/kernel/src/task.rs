//! Task placement: which core(s) a task may run on.
//!
//! One annotation covers both hardware models:
//!
//! - **AMP** (e.g. STM32H745: M7 + M4 run separate kernel images): each
//!   kernel instance spawns only the tasks whose placement matches its own
//!   core/cluster: placement resolves at boot, per image.
//! - **SMP** (e.g. big.LITTLE A-series clusters): placement becomes the
//!   affinity mask the scheduler honors when picking a core (M5).

use core::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CoreId(pub u8);

impl core::fmt::Display for CoreId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ClusterId(pub u8);

/// Which cores are allowed to run a task.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Affinity {
    /// Cores whose id is set in the bitmask, e.g. `1 << 0 | 1 << 2`.
    Cores(u32),
    /// Any core of this cluster. Distinct from a mask because cluster
    /// membership is known to the platform at boot, not here.
    Cluster(ClusterId),
}

/// Where a task may run, and whether it may move once it is running.
///
/// Under AMP each kernel image evaluates this for itself, so a placement
/// naming several cores yields one instance per matching kernel. Under
/// SMP the same placement is one task eligible on those cores.
///
/// The two axes are independent. `cores(0, 1)` means "placed on core 0
/// or 1 at spawn, then fixed there": still analysable per core;
/// `cores(0, 1).smp()` lets the scheduler move it between them, trading
/// predictable cache warmth for throughput.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Placement {
    pub affinity: Affinity,
    /// Set by `.smp()`: the scheduler may migrate the task between the
    /// cores `affinity` allows.
    ///
    /// Not yet honoured: migration needs the SMP scheduler (one kernel
    /// over N cores). Until then the task stays where it spawned, which
    /// is the stricter behaviour.
    pub smp: bool,
}

impl Placement {
    /// Exactly this core. Ids at or beyond the mask width select no
    /// core, which is how a task is deliberately given no home.
    pub const fn core(id: u8) -> Self {
        let bit = if id < 32 { 1u32 << id } else { 0 };
        Self { affinity: Affinity::Cores(bit), smp: false }
    }

    /// Any core in the bitmask.
    pub const fn cores(mask: u32) -> Self {
        Self { affinity: Affinity::Cores(mask), smp: false }
    }

    /// Any core of this cluster.
    pub const fn cluster(id: u8) -> Self {
        Self { affinity: Affinity::Cluster(ClusterId(id)), smp: false }
    }

    /// Let the scheduler migrate this task between the cores its
    /// affinity allows. Without it the task is placed once and stays.
    pub const fn smp(self) -> Self {
        Self { smp: true, ..self }
    }

    /// Whether the kernel instance on `core`/`cluster` owns this task.
    ///
    /// A placement describes **one** task, so exactly one kernel must
    /// create it however many cores the placement allows. The owner is
    /// the lowest-numbered eligible core, which every kernel can work out
    /// alone, so AMP and SMP give the same answer: `cores(0, 1)` is one
    /// task eligible on either, started on core 0.
    ///
    /// To run work on several cores, declare several tasks.
    pub fn matches(self, core: CoreId, cluster: ClusterId) -> bool {
        match self.affinity {
            Affinity::Cores(mask) => mask != 0 && mask.trailing_zeros() == core.0 as u32,
            Affinity::Cluster(c) => {
                c == cluster && lowest_in_cluster(c).map_or(true, |low| low == core.0)
            }
        }
    }
}

static CURRENT_CORE: AtomicU8 = AtomicU8::new(0);
static CURRENT_CLUSTER: AtomicU8 = AtomicU8::new(0);

/// The SoC's cores, so a placement naming several of them can be resolved
/// to exactly one owner without the kernels having to agree at runtime.
static mut TOPOLOGY: &[thyra_hal::dt::CpuNode] = &[];

/// Record which core/cluster this kernel instance runs on, and the SoC's
/// core list (from BootInfo).
pub fn set_topology(core: CoreId, cluster: ClusterId, cpus: &'static [thyra_hal::dt::CpuNode]) {
    CURRENT_CORE.store(core.0, Ordering::Relaxed);
    CURRENT_CLUSTER.store(cluster.0, Ordering::Relaxed);
    // SAFETY: written once from `main` before any task exists.
    unsafe { TOPOLOGY = cpus };
}

fn topology() -> &'static [thyra_hal::dt::CpuNode] {
    // SAFETY: written once in `set_topology`; read-only thereafter.
    unsafe { *core::ptr::addr_of!(TOPOLOGY) }
}

/// Lowest core id in `cluster`, or `None` if the board declared no cores.
fn lowest_in_cluster(cluster: ClusterId) -> Option<u8> {
    topology()
        .iter()
        .filter(|c| c.cluster == Some(cluster.0))
        .map(|c| c.id)
        .min()
}

pub fn current_core() -> CoreId {
    CoreId(CURRENT_CORE.load(Ordering::Relaxed))
}

pub fn current_cluster() -> ClusterId {
    ClusterId(CURRENT_CLUSTER.load(Ordering::Relaxed))
}

// ---- The Task slot: safe, boilerplate-free spawning ------------------------

use core::cell::{Cell, UnsafeCell};
use core::sync::atomic::AtomicBool;

use crate::sched::{self, SpawnError, ThreadId};

/// Non-generic head of a [`Task`], so one trampoline serves every stack size.
#[repr(C)]
pub struct TaskHeader {
    taken: AtomicBool,
    entry: Cell<usize>,
    arg: Cell<usize>,
    tid: Cell<usize>,
}

// 256-byte alignment: the MPU guard region at the base is 256 B (big
// enough that a single oversized stack frame can't stride over it), and
// MPU regions must be size-aligned.
// Guard granularity is the arch's: a 256-byte MPU region on Cortex-M,
// a 4 KiB page where an MMU does the protecting. A stack whose base is
// not guard-aligned would have its guard cover the neighbour below, so
// the alignment follows the guard, not the other way round.
#[cfg_attr(target_arch = "aarch64", repr(align(4096)))]
#[cfg_attr(not(target_arch = "aarch64"), repr(align(256)))]
struct AlignedStack<const N: usize>([u8; N]);

/// A static task slot: owns its stack, spawns safely, single-use until
/// [`Task::release`]d after a join.
///
/// ```ignore
/// static BLINKY: Task<4096> = Task::new();
/// BLINKY.spawn("blinky", 2, || unreachable!())?; // plain fn(): no unsafe
/// ```
///
/// Usually declared through the [`crate::tasks!`] macro rather than by hand.
#[repr(C)]
pub struct Task<const STACK_SIZE: usize> {
    hdr: TaskHeader,
    stack: UnsafeCell<AlignedStack<STACK_SIZE>>,
}

// SAFETY: `taken` gates the stack to exactly one thread; header cells are
// written only before that thread starts.
unsafe impl<const N: usize> Sync for Task<N> {}

extern "C" fn tramp_no_arg(hdr: usize) {
    let hdr = unsafe { &*(hdr as *const TaskHeader) };
    let entry: fn() = unsafe { core::mem::transmute(hdr.entry.get()) };
    entry();
}

extern "C" fn tramp_arg(hdr: usize) {
    let hdr = unsafe { &*(hdr as *const TaskHeader) };
    let entry: fn(usize) = unsafe { core::mem::transmute(hdr.entry.get()) };
    entry(hdr.arg.get());
}

impl<const N: usize> Task<N> {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Self {
            hdr: TaskHeader {
                taken: AtomicBool::new(false),
                entry: Cell::new(0),
                arg: Cell::new(0),
                tid: Cell::new(0),
            },
            stack: UnsafeCell::new(AlignedStack([0; N])),
        }
    }

    /// Spawn a plain `fn()` on this slot's stack. Safe: the slot owns the
    /// stack and refuses double-use.
    /// Like [`Task::spawn`] but pinned from the start: the thread is
    /// created with `cores` as its affinity mask, so it can never be
    /// picked up elsewhere in the window between spawning and a later
    /// `set_affinity` (a race the SMP suite case found immediately).
    pub fn spawn_on(
        &'static self,
        name: &'static str,
        prio: u8,
        cores: u8,
        entry: fn(),
    ) -> Result<ThreadId, SpawnError> {
        self.spawn_inner(name, prio, tramp_no_arg, entry as usize, 0, cores)
    }

    pub fn spawn(&'static self, name: &'static str, prio: u8, entry: fn()) -> Result<ThreadId, SpawnError> {
        self.spawn_inner(name, prio, tramp_no_arg, entry as usize, 0, 0)
    }

    /// Like [`Task::spawn`] but the entry takes an argument (e.g. one
    /// function driving several tasks with different identities).
    pub fn spawn_arg(
        &'static self,
        name: &'static str,
        prio: u8,
        entry: fn(usize),
        arg: usize,
    ) -> Result<ThreadId, SpawnError> {
        self.spawn_inner(name, prio, tramp_arg, entry as usize, arg, 0)
    }

    fn spawn_inner(
        &'static self,
        name: &'static str,
        prio: u8,
        tramp: sched::Entry,
        entry: usize,
        arg: usize,
        affinity: u8,
    ) -> Result<ThreadId, SpawnError> {
        if crate::rmw::swap_bool(&self.hdr.taken, true, core::sync::atomic::Ordering::AcqRel) {
            return Err(SpawnError::AlreadySpawned);
        }
        self.hdr.entry.set(entry);
        self.hdr.arg.set(arg);
        // SAFETY: `taken` guarantees exclusive use of this slot's stack,
        // which is 'static and 16-aligned.
        let r = unsafe {
            sched::spawn_raw(
                name,
                tramp,
                &self.hdr as *const TaskHeader as usize,
                self.stack.get() as *mut u8,
                N,
                prio,
                affinity,
            )
        };
        match r {
            Ok(tid) => {
                self.hdr.tid.set(tid.0);
                Ok(tid)
            }
            Err(e) => {
                self.hdr.taken.store(false, core::sync::atomic::Ordering::Release);
                Err(e)
            }
        }
    }

    /// Make the slot spawnable again. Only succeeds once the previous
    /// thread has exited AND been joined (its TCB reaped), so the stack is
    /// provably unreferenced: which is what keeps this safe.
    pub fn release(&'static self) -> bool {
        if self.hdr.taken.load(core::sync::atomic::Ordering::Acquire)
            && sched::slot_is_free(self.hdr.tid.get())
        {
            self.hdr.taken.store(false, core::sync::atomic::Ordering::Release);
            true
        } else {
            false
        }
    }
}

/// Declare an application's task table and generate its `spawn_all`.
///
/// ```ignore
/// use thyra_kernel::prelude::*;
///
/// fn blinky_main(_: usize) { /* ... */ }
///
/// tasks! {
///     @init { timer::set_heartbeat(false); }                 // optional
///     blinky { run: blinky_main, prio: 2, stack: 4096,
///              on: Placement::core(0) }
///     sensor { run: sensor_main, prio: 1, stack: 4096, arg: 7,
///              on: Placement::cluster(1) }
/// }
/// ```
///
/// Each entry becomes a `static Task<STACK>`; `spawn_all(core, cluster)`
/// spawns those whose placement matches the calling kernel instance. `on:`
/// is any runtime expression evaluating to a [`Placement`].
#[macro_export]
macro_rules! tasks {
    (
        $( @init $init:block )?
        $( $name:ident {
            run: $entry:expr,
            prio: $prio:expr,
            stack: $stack:expr
            $(, arg: $arg:expr )?
            $(, on: $on:expr )?
            $(,)?
        } )*
    ) => {
        $(
            #[allow(non_upper_case_globals)]
            static $name: $crate::task::Task<{ $stack }> = $crate::task::Task::new();
        )*

        pub fn spawn_all(core: $crate::task::CoreId, cluster: $crate::task::ClusterId) {
            $( $init )?
            let _ = (core, cluster);
            $(
                {
                    #[allow(unused_imports)]
                    use $crate::task::{ClusterId, CoreId, Placement};
                    let on: Placement = $crate::__tasks_default!(
                        compile_error!("tasks! entry needs `on:`") $(, $on)?
                    );
                    if on.matches(core, cluster) {
                        $name
                            .spawn_arg(
                                stringify!($name),
                                $prio,
                                $entry,
                                $crate::__tasks_default!(0usize $(, $arg)?),
                            )
                            .expect(concat!("spawn ", stringify!($name)));
                    }
                }
            )*
        }
    };
}

/// Implementation detail of [`tasks!`].
#[doc(hidden)]
#[macro_export]
macro_rules! __tasks_default {
    ($default:expr) => {
        $default
    };
    ($default:expr, $value:expr) => {
        $value
    };
}

// ---- Linker-section task registry ------------------------------------------
// `#[thyra_kernel::task]` expands to a spawn-hook fn pointer placed in the
// `.thyra_tasks` section (see the platform linker scripts). Walking it at
// boot spawns every annotated task whose placement matches: no central
// task list exists anywhere.

type SpawnHook = fn(CoreId, ClusterId);

/// Spawn every `#[task]`-annotated function registered in this image.
pub fn spawn_registered(core: CoreId, cluster: ClusterId) {
    extern "C" {
        #[cfg_attr(target_os = "macos", link_name = "\x01section$start$__DATA$thyra_tasks")]
        static __thyra_tasks_start: u8;
        #[cfg_attr(target_os = "macos", link_name = "\x01section$end$__DATA$thyra_tasks")]
        static __thyra_tasks_end: u8;
    }
    unsafe {
        let start = core::ptr::addr_of!(__thyra_tasks_start) as usize;
        let end = core::ptr::addr_of!(__thyra_tasks_end) as usize;
        let mut p = start;
        while p < end {
            let hook = *(p as *const SpawnHook);
            hook(core, cluster);
            p += core::mem::size_of::<SpawnHook>();
        }
    }
}

/// Declare this crate as a ThyraOS application: expands to the
/// `spawn_all` entry the `app-current` facade re-exports, which both
/// hands the kernel this image's `#[task]` registrations and anchors the
/// crate into the link (unreferenced archive members are dropped,
/// `#[used]` or not).
#[macro_export]
macro_rules! app {
    () => {
        pub fn spawn_all(core: $crate::task::CoreId, cluster: $crate::task::ClusterId) {
            $crate::task::spawn_registered(core, cluster);
        }
    };
}
