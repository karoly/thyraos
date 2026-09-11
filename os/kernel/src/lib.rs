//! ThyraOS kernel core.
//!
//! Everything in this crate is architecture- and platform-agnostic. Arch
//! specifics (exception vectors, context switch, timers) live in `arch/*`;
//! device access lives in `drivers/`; the `platform/*` binary crates tie a
//! specific board or QEMU machine together with this core.

#![no_std]

/// The `#[task]` attribute: annotate a function to declare it as a task.
pub use thyra_macros::task;

#[cfg(test)]
extern crate std;

pub mod api;
pub mod console;
pub mod dev;
pub mod hook;
pub mod init;
pub mod ipc;
pub mod irq;
pub mod loader;
pub mod machine;
pub mod mem;
pub mod pool;
pub mod queue;
pub mod rmw;
pub mod ring;
pub mod sched;
pub mod swtimer;
pub mod sync;
pub mod task;
pub mod timer;
pub mod waitset;

#[cfg(test)]
mod host_tests;

/// One-stop imports for application code:
/// `use thyra_kernel::prelude::*;`
pub mod prelude {
    pub use crate::console;
    pub use crate::ipc::{self, Channel};
    pub use crate::irq;
    pub use crate::sched::{self, sleep, sleep_for, sleep_ms, sleep_until, yield_now, SpawnError, ThreadId};
    pub use crate::pool::Pool;
    pub use crate::queue::Queue;
    pub use crate::ring::{ByteRing, ByteSource};
    pub use crate::swtimer;
    pub use crate::sync::{EventFlags, Mutex, Semaphore};
    pub use crate::task::{self, current_cluster, current_core, ClusterId, CoreId, Placement, Task};
    pub use crate::timer::{self, Periodic};
    pub use crate::{app, kprint, kprintln, tasks};
    pub use thyra_macros::task;
}

pub const NAME: &str = "ThyraOS";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Platform facts recorded at boot: the shell reports them (`lscore`,
/// `lsmem`, `reboot`) and the app ABI serves them to programs
/// (`core_info`). Ungated: whether an application can enumerate its
/// cores must not depend on a human shell being compiled in. Set once
/// from [`main`] before any task runs, read-only thereafter, so a
/// plain static needs no lock.
pub struct Platform {
    pub cpus: &'static [thyra_hal::dt::CpuNode],
    // memories/arch are read only by the shell's lsmem/banner; a
    // shell-less build records them but never reads them.
    pub memories: &'static [thyra_hal::dt::MemNode],
    pub reboot: fn() -> !,
    pub measure_cpu_hz: fn() -> u32,
    pub core_id: u8,
    pub platform: &'static str,
    pub arch: &'static str,
}

pub(crate) static mut PLATFORM: Platform = Platform {
    cpus: &[],
    memories: &[],
    reboot: no_reboot,
    measure_cpu_hz: no_measure,
    core_id: 0,
    platform: "",
    arch: "",
};

pub fn platform() -> &'static Platform {
    // SAFETY: written once in `main` before the scheduler starts; every
    // later access is a read.
    unsafe { &*core::ptr::addr_of!(PLATFORM) }
}

/// Latch the platform facts at boot.
fn record_platform(boot_info: &BootInfo) {
    // SAFETY: single-threaded here; the scheduler has not started, so
    // nothing else can observe this write.
    unsafe {
        PLATFORM = Platform {
            cpus: boot_info.cpus,
            memories: boot_info.memories,
            reboot: boot_info.reboot,
            measure_cpu_hz: boot_info.measure_cpu_hz,
            core_id: boot_info.core_id,
            platform: boot_info.platform,
            arch: boot_info.arch,
        };
    }
}

/// The firmware-passed device tree blob's address; 0 when the boot path
/// provided none. Written once in [`main`] before any task runs.
static mut DTB_ADDR: usize = 0;

/// Address of the flattened device tree the previous boot stage handed
/// over, if any (QEMU and U-Boot's `booti`/`bootm` pass one; chainloads
/// via `go` do not).
pub fn dtb_addr() -> Option<usize> {
    // SAFETY: written once before the scheduler starts, read-only after.
    let a = unsafe { core::ptr::read(core::ptr::addr_of!(DTB_ADDR)) };
    (a != 0).then_some(a)
}

/// This core's clock measured via the platform's hook (0 where the
/// part has no independent reference). Lets e.g. an AMP peer's query
/// server report its own measured clock without knowing the platform.
pub fn measure_cpu_hz() -> u32 {
    (platform().measure_cpu_hz)()
}

/// The platform string recorded at boot ("stm32h745i-disco/m7", ...).
pub fn platform_name() -> &'static str {
    platform().platform
}

/// Reboot this kernel through the platform hook. On a secondary AMP
/// core the hook may restart just that core's image rather than the
/// SoC, which is what makes remote lifecycle control possible.
pub fn reboot() -> ! {
    (platform().reboot)()
}

/// The arch's code-coherency op, recorded at boot for the app loader.
static mut SYNC_CODE: fn(usize, usize) = no_sync_code;

pub(crate) fn sync_code(start: usize, len: usize) {
    // SAFETY: written once before the scheduler starts, read-only after.
    (unsafe { core::ptr::read(core::ptr::addr_of!(SYNC_CODE)) })(start, len)
}

/// Fallback for platforms/emulators where nothing is required.
pub fn no_sync_code(_start: usize, _len: usize) {}

/// Fallback where the core has no independent clock reference.
pub fn no_measure() -> u32 {
    0
}

/// Fallback for platforms with no reset path wired yet.
pub fn no_reboot() -> ! {
    console::println(format_args!("reboot: not wired for this platform"));
    loop {
        core::hint::spin_loop();
    }
}

/// Print the product banner. Called once, by the platform that owns the
/// console (secondary AMP cores must not repeat it).
pub fn banner() {
    console::println(format_args!(""));
    console::println(format_args!("{} v{}", NAME, VERSION));
}

/// Kernel entry, called by the platform crate once a console exists.
///
/// Milestone M3: preemptive scheduling. The boot context becomes the idle
/// thread after spawning the demo workload.
pub fn main(boot_info: &BootInfo) -> ! {
    task::set_topology(
        task::CoreId(boot_info.core_id),
        task::ClusterId(boot_info.cluster_id),
        boot_info.cpus,
    );
    record_platform(boot_info);
    // SAFETY: single-threaded here, before the scheduler starts.
    unsafe { DTB_ADDR = boot_info.dtb };
    unsafe { SYNC_CODE = boot_info.sync_code };
    ipc::set_shared_region(boot_info.shared_ipc);
    ipc::set_notify(boot_info.ipc_notify);
    irq::set_registrar(boot_info.irq_register);
    console::stdin_init();
    // The RAM this image was linked into, before any driver can claim
    // a span: everything the linker put here is spoken for.
    mem::reserve_image();
    sched::init_smp(boot_info.sched_api, boot_info.cores.max(1));
    (boot_info.app_tasks)(
        task::CoreId(boot_info.core_id),
        task::ClusterId(boot_info.cluster_id),
    );
    (boot_info.platform_tasks)();
    init::start(
        task::CoreId(boot_info.core_id),
        task::ClusterId(boot_info.cluster_id),
    );

    (boot_info.irq_init)();
    let sched = if boot_info.preemptive {
        "preemptive"
    } else {
        "NO TIMER INTERRUPT: scheduler cannot preempt"
    };
    if boot_info.dtb != 0 {
        console::println(format_args!(
            "core {} (cluster {}) online: {} / {}, {} Hz {sched}, dtb {:#x}",
            boot_info.core_id, boot_info.cluster_id, boot_info.arch, boot_info.platform,
            timer::TICK_HZ, boot_info.dtb
        ));
    } else {
        console::println(format_args!(
            "core {} (cluster {}) online: {} / {}, {} Hz {sched}",
            boot_info.core_id, boot_info.cluster_id, boot_info.arch, boot_info.platform,
            timer::TICK_HZ
        ));
    }

    // We are the idle thread now; from here on, spawns preempt.
    sched::set_live();
    loop {
        (boot_info.idle)();
    }
}

/// What the platform hands the kernel at boot.
pub struct BootInfo {
    pub arch: &'static str,
    pub platform: &'static str,
    /// Physical address of the device tree blob the previous boot stage gave us.
    pub dtb: usize,
    /// Install exception vectors, bring up the interrupt controller, arm the
    /// periodic timer at [`timer::TICK_HZ`], and unmask interrupts.
    pub irq_init: fn(),
    /// Sleep until the next interrupt.
    pub idle: fn(),
    /// Low-power "halt forever" for this architecture.
    pub park: fn() -> !,
    /// Make freshly written bytes executable (cache coherency for
    /// loaded code); `no_sync_code` where nothing is needed.
    pub sync_code: fn(usize, usize),
    /// Reset the SoC. Not architectural on most parts (Cortex-M has
    /// `AIRCR.SYSRESETREQ`, but an i.MX7 needs its watchdog), so the
    /// platform supplies it; `no_reboot` where nothing is wired.
    pub reboot: fn() -> !,
    /// Every core of the SoC, including ones this kernel does not run on
    /// (`lscore` prints these). Empty where a board hasn't declared them.
    pub cpus: &'static [thyra_hal::dt::CpuNode],
    /// The SoC memory map as `lsmem` prints it. Empty where undeclared.
    pub memories: &'static [thyra_hal::dt::MemNode],
    /// Whether `irq_init` established a periodic tick. False means the
    /// scheduler cannot preempt, and the banner says so instead of
    /// claiming "preemptive".
    pub preemptive: bool,
    /// Measure this core's actual clock, in Hz. `lscore` reports it
    /// beside the board's declared figure, so a wrong constant or an
    /// unexpected bootloader clock setup shows up instead of hiding.
    /// Returns 0 where the part has no clock reference independent of
    /// the core (any Cortex-M).
    pub measure_cpu_hz: fn() -> u32,
    /// Which core and cluster this kernel instance runs on. On AMP parts
    /// each image states its own; under SMP (M5) the boot core reports and
    /// secondaries discover theirs.
    pub core_id: u8,
    pub cluster_id: u8,
    /// Base of a memory region all cores can access (each through its own
    /// alias), for cross-core channels; 0 on single-kernel platforms.
    pub shared_ipc: usize,
    /// Ring the peer core's IPC doorbell (no-op on single-kernel platforms).
    /// Ring the peer core's doorbell, or `None` where the platform has
    /// none. Not the same as a hook that does nothing: a board with no
    /// doorbell has to poll shared memory instead, and the kernel can
    /// only know to do that if the absence is stated.
    pub ipc_notify: Option<fn()>,
    /// Bind a handler to an interrupt-controller line (NVIC/GIC/PLIC);
    /// no-op where dynamic registration isn't wired yet.
    pub irq_register: fn(usize, fn()),
    /// Spawns the application's tasks (see the `thyra-examples` crate):
    /// called once the scheduler is up, with this instance's core/cluster
    /// so placement annotations can be honored.
    pub app_tasks: fn(task::CoreId, task::ClusterId),
    /// Platform hook to spawn platform-private threads (e.g. a cross-core
    /// log pump); runs after the scheduler is up, before interrupts.
    pub platform_tasks: fn(),
    /// The architecture's scheduler hooks, bundled by the arch crate
    /// (e.g. `thyra_arch_armv7em::SCHED_API`).
    pub sched_api: sched::ArchApi,
    /// How many cores THIS kernel image schedules on: 1 for the AMP
    /// model (one image per core) and the single-core boards, more
    /// when the image drives secondaries itself (SMP).
    pub cores: usize,
}
