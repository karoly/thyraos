//! The default app: the one user-facing program an image runs after its
//! services are up (init, in the Unix sense). It is a general slot, not
//! shell-specific: the shell registers one, a GUI shell or a
//! purpose-built application would register another. See ADR 0001.
//!
//! An image declares its default app with [`default_app!`], which places
//! a spawn hook in the `.thyra_init` linker section. The kernel starts
//! the single registered app after `platform_tasks`; system services
//! (drivers, netd, the software timer) keep auto-spawning as `#[task]`s
//! and are not init.

use crate::task::{ClusterId, CoreId};

/// A registered default app: a name for the boot log and the spawn hook
/// that starts it on the console-owning core.
#[repr(C)]
pub struct DefaultApp {
    pub name: &'static str,
    pub spawn: fn(CoreId, ClusterId),
}

/// Declare this image's default app (init). Exactly one per image; the
/// kernel logs which one it started, and warns if an image registered
/// more than one.
#[macro_export]
macro_rules! default_app {
    ($name:literal, $spawn:expr) => {
        #[cfg_attr(not(target_os = "macos"), link_section = ".thyra_init")]
        #[cfg_attr(target_os = "macos", link_section = "__DATA,thyra_init")]
        #[used]
        static DEFAULT_APP: $crate::init::DefaultApp = $crate::init::DefaultApp {
            name: $name,
            spawn: $spawn,
        };
    };
}

/// Every default app registered in this image (normally zero or one).
pub fn registry() -> &'static [DefaultApp] {
    extern "C" {
        #[cfg_attr(target_os = "macos", link_name = "\x01section$start$__DATA$thyra_init")]
        static __thyra_init_start: u8;
        #[cfg_attr(target_os = "macos", link_name = "\x01section$end$__DATA$thyra_init")]
        static __thyra_init_end: u8;
    }
    unsafe {
        let start = core::ptr::addr_of!(__thyra_init_start) as usize;
        let end = core::ptr::addr_of!(__thyra_init_end) as usize;
        core::slice::from_raw_parts(
            start as *const DefaultApp,
            (end - start) / core::mem::size_of::<DefaultApp>(),
        )
    }
}

/// Start the image's default app on the console-owning core. Called by
/// [`crate::main`] after services are up. An image with no default app
/// (a headless application that spawns its own `#[task]`s) is fine; more
/// than one is a build mistake, reported rather than hidden.
pub fn start(core: CoreId, cluster: ClusterId) {
    match registry() {
        [] => {}
        [app] => {
            crate::kprintln!("init: {}", app.name);
            (app.spawn)(core, cluster);
        }
        apps => {
            crate::kprintln!("init: {} default apps registered; starting none", apps.len());
            for app in apps {
                crate::kprintln!("  - {}", app.name);
            }
        }
    }
}
