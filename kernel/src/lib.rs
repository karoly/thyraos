//! ThyraOS kernel core.
//!
//! Everything in this crate is architecture- and platform-agnostic. Arch
//! specifics (exception vectors, context switch, timers) live in `arch/*`;
//! device access lives in `drivers/`; the `platform/*` binary crates tie a
//! specific board or QEMU machine together with this core.

#![no_std]

/// The `#[task]` attribute: annotate a function to declare it as a task.
pub use thyra_macros::task;

pub mod console;
pub mod ipc;
pub mod irq;
pub mod sched;
#[cfg(feature = "shell")]
pub mod shell;
pub mod sync;
pub mod task;
pub mod timer;

/// One-stop imports for application code:
/// `use thyra_kernel::prelude::*;`
pub mod prelude {
    pub use crate::console;
    pub use crate::ipc::{self, Channel};
    pub use crate::irq;
    pub use crate::sched::{self, sleep, sleep_for, sleep_ms, sleep_until, yield_now, SpawnError, ThreadId};
    pub use crate::sync::{Mutex, Semaphore};
    pub use crate::task::{self, current_cluster, current_core, ClusterId, CoreId, Placement, Task};
    pub use crate::timer::{self, Periodic};
    pub use crate::{app, kprint, kprintln, tasks};
    pub use thyra_macros::task;
}

pub const NAME: &str = "ThyraOS";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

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
    );
    ipc::set_shared_region(boot_info.shared_ipc);
    ipc::set_notify(boot_info.ipc_notify);
    irq::set_registrar(boot_info.irq_register);
    console::stdin_init();
    sched::init(boot_info.sched_api);
    (boot_info.app_tasks)(
        task::CoreId(boot_info.core_id),
        task::ClusterId(boot_info.cluster_id),
    );
    (boot_info.platform_tasks)();

    (boot_info.irq_init)();
    if boot_info.dtb != 0 {
        console::println(format_args!(
            "core {} (cluster {}) online — {} / {}, {} Hz preemptive, dtb {:#x}",
            boot_info.core_id, boot_info.cluster_id, boot_info.arch, boot_info.platform,
            timer::TICK_HZ, boot_info.dtb
        ));
    } else {
        console::println(format_args!(
            "core {} (cluster {}) online — {} / {}, {} Hz preemptive",
            boot_info.core_id, boot_info.cluster_id, boot_info.arch, boot_info.platform,
            timer::TICK_HZ
        ));
    }

    // We are the idle thread now.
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
    /// Which core and cluster this kernel instance runs on. On AMP parts
    /// each image states its own; under SMP (M5) the boot core reports and
    /// secondaries discover theirs.
    pub core_id: u8,
    pub cluster_id: u8,
    /// Base of a memory region all cores can access (each through its own
    /// alias), for cross-core channels; 0 on single-kernel platforms.
    pub shared_ipc: usize,
    /// Ring the peer core's IPC doorbell (no-op on single-kernel platforms).
    pub ipc_notify: fn(),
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
}
