//! ThyraOS example applications.
//!
//! Each example is a module exporting `spawn_all(core, cluster)`, which the
//! platform hands to the kernel as `BootInfo::app_tasks`. Pick one with
//! `cargo xtask run <arch> --example <name>`; with no example the
//! image boots straight to the shell:
//!
//! | example     | shows                                                    |
//! | ----------- | -------------------------------------------------------- |
//! | `hello`     | the smallest possible task: spawn + sleep + print        |
//! | `pingpong`  | two tasks sharing one entry fn, handshaking via atomics  |
//! | `multicore` | placement annotations; on the H745, a task on the M4    |
//! | `mutex`     | blocking mutex + priority inheritance (inversion demo)   |
//! | `lifecycle` | tasks that exit, join, and recycle their slots           |
//! | `channel`   | typed cross-core request/response over shared memory     |
//! | `shell`     | interactive console shell (ps, uptime, prime-on-the-M4)  |
//! | `appshell`  | the shell as an application, over the ABI (init: shell-app) |
//! | `hal-demo`  | GPIO/EXTI/RNG drivers via the board device tree (DISCO)  |

#![no_std]

// Every example image's default app (init) is the interactive shell,
// unless the `appshell` example selects the ABI-only shell instead. This
// is the one place an image names its init; see ADR 0001.
#[cfg(not(feature = "appshell"))]
thyra_kernel::default_app!("shell", thyra_shell::spawn_hook);
#[cfg(feature = "appshell")]
thyra_kernel::default_app!("shell-app", thyra_app_shell::spawn_hook);

#[cfg(feature = "hello")]
mod hello;

#[cfg(feature = "pingpong")]
mod pingpong;

#[cfg(feature = "multicore")]
mod multicore;

#[cfg(feature = "mutex")]
mod mutex;

#[cfg(feature = "lifecycle")]
mod lifecycle;

#[cfg(feature = "channel")]
mod channel;

#[cfg(feature = "shell")]
pub(crate) mod shell;

#[cfg(feature = "suite")]
mod suite;

#[cfg(feature = "hal-demo")]
mod hal_demo;

#[cfg(all(feature = "shell", feature = "board-devices"))]
mod board_cmds;

#[cfg(feature = "s2lp-bench")]
mod s2lp_bench;

#[cfg(any(feature = "s2lp-bench", feature = "stm32h7-bench"))]
pub(crate) mod panel;

/// Spawn every `#[task]`-annotated function in the selected example whose
/// placement matches this kernel instance (linker-section registry).
pub fn spawn_all(core: thyra_kernel::task::CoreId, cluster: thyra_kernel::task::ClusterId) {
    // A board whose interface is its panel starts there: this image is
    // run from a power bank with no console attached. It is a task of
    // its own, so the shell comes up alongside it as usual.
    #[cfg(feature = "s2lp-bench")]
    panel::spawn_hunt();
    thyra_kernel::task::spawn_registered(core, cluster);
}

