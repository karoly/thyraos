//! Task placement: which core(s) a task may run on.
//!
//! One annotation covers both hardware models:
//!
//! - **AMP** (e.g. STM32H745: CM7 + CM4 run separate kernel images): each
//!   kernel instance spawns only the tasks whose placement matches its own
//!   core/cluster — placement resolves at boot, per image.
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Placement {
    /// Runs anywhere. On AMP this means EVERY kernel image spawns its own
    /// instance of the task — use deliberately.
    Any,
    /// Exactly this core.
    Core(CoreId),
    /// Any core of this cluster (e.g. "the low-power cluster").
    Cluster(ClusterId),
}

impl Placement {
    pub fn matches(self, core: CoreId, cluster: ClusterId) -> bool {
        match self {
            Placement::Any => true,
            Placement::Core(c) => c == core,
            Placement::Cluster(c) => c == cluster,
        }
    }
}

static CURRENT_CORE: AtomicU8 = AtomicU8::new(0);
static CURRENT_CLUSTER: AtomicU8 = AtomicU8::new(0);

/// Record which core/cluster this kernel instance runs on (from BootInfo).
pub fn set_topology(core: CoreId, cluster: ClusterId) {
    CURRENT_CORE.store(core.0, Ordering::Relaxed);
    CURRENT_CLUSTER.store(cluster.0, Ordering::Relaxed);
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
#[repr(align(256))]
struct AlignedStack<const N: usize>([u8; N]);

/// A static task slot: owns its stack, spawns safely, single-use until
/// [`Task::release`]d after a join.
///
/// ```ignore
/// static BLINKY: Task<4096> = Task::new();
/// BLINKY.spawn("blinky", 2, || unreachable!())?; // plain fn() — no unsafe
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
    pub fn spawn(&'static self, name: &'static str, prio: u8, entry: fn()) -> Result<ThreadId, SpawnError> {
        self.spawn_inner(name, prio, tramp_no_arg, entry as usize, 0)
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
        self.spawn_inner(name, prio, tramp_arg, entry as usize, arg)
    }

    fn spawn_inner(
        &'static self,
        name: &'static str,
        prio: u8,
        tramp: sched::Entry,
        entry: usize,
        arg: usize,
    ) -> Result<ThreadId, SpawnError> {
        if self.hdr.taken.swap(true, core::sync::atomic::Ordering::AcqRel) {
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
    /// provably unreferenced — which is what keeps this safe.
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
///     blinky { run: blinky_main, prio: 2, stack: 4096 }      // Placement::Any
///     sensor { run: sensor_main, prio: 1, stack: 4096, arg: 7,
///              on: Placement::Cluster(ClusterId(1)) }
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
                    let on: Placement = $crate::__tasks_default!(Placement::Any $(, $on)?);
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
// boot spawns every annotated task whose placement matches — no central
// task list exists anywhere.

type SpawnHook = fn(CoreId, ClusterId);

/// Spawn every `#[task]`-annotated function registered in this image.
pub fn spawn_registered(core: CoreId, cluster: ClusterId) {
    extern "C" {
        static __thyra_tasks_start: u8;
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
