//! ThyraOS example applications.
//!
//! Each example is a module exporting `spawn_all(core, cluster)`, which the
//! platform hands to the kernel as `BootInfo::app_tasks`. Pick one with
//! `cargo xtask run <arch> --example <name>`:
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
//! | `hal-demo`  | GPIO/EXTI/RNG drivers via the board device tree (DISCO)  |

#![no_std]

// Every example image carries the interactive shell, as it did when the
// shell lived in the kernel: the platform dependency turned the kernel's
// `shell` feature on for all of them. The shell task now self-registers
// from `thyra-shell`, so anchor it here (a `#[used]` reference the linker
// cannot drop) to keep that behaviour for images that never call into it.
#[used]
static _SHELL_ANCHOR: fn() = thyra_shell::anchor;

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
mod shell;

#[cfg(feature = "suite")]
mod suite;

#[cfg(feature = "hal-demo")]
mod hal_demo;

#[cfg(all(feature = "shell", feature = "board-devices"))]
mod board_cmds;

/// Spawn every `#[task]`-annotated function in the selected example whose
/// placement matches this kernel instance (linker-section registry).
pub fn spawn_all(core: thyra_kernel::task::CoreId, cluster: thyra_kernel::task::ClusterId) {
    thyra_kernel::task::spawn_registered(core, cluster);
}

#[cfg(not(any(feature = "hello", feature = "pingpong", feature = "multicore", feature = "mutex", feature = "lifecycle", feature = "channel", feature = "shell", feature = "suite", feature = "hal-demo")))]
compile_error!(
    "select an example: build with `cargo xtask run <arch> --example <name>` \
     or pass `-F thyra-images/<name>` (hello, pingpong, multicore, mutex, lifecycle, channel, shell, suite, hal-demo)"
);
