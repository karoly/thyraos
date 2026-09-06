//! The shell command registry: the [`Command`] type, the [`command!`]
//! macro that self-registers one into a linker section, and the walk
//! over that section.
//!
//! A zero-dependency leaf. A command is just a `(name, help, fn)` in a
//! linker section, and placing one costs nothing at runtime, so any
//! crate can declare commands unconditionally: a board's device
//! bring-up, the platform userland, an application. The interactive
//! session that runs them lives in `thyra-shell`; without it the
//! entries are harmless dead data. Nothing here touches the kernel.

#![cfg_attr(not(test), no_std)]

/// A registered shell command (placed in the `.thyra_commands` linker
/// section by [`command!`]).
#[repr(C)]
pub struct Command {
    pub name: &'static str,
    pub help: &'static str,
    /// Receives the rest of the line after the command word, trimmed.
    pub run: fn(&str),
}

/// Register a shell command from anywhere in the tree.
#[macro_export]
macro_rules! command {
    ($name:literal, $help:literal, $run:expr) => {
        const _: () = {
            #[cfg_attr(not(target_os = "macos"), link_section = ".thyra_commands")]
            #[cfg_attr(target_os = "macos", link_section = "__DATA,thyra_commands")]
            #[used]
            static COMMAND: $crate::Command = $crate::Command {
                name: $name,
                help: $help,
                run: $run,
            };
        };
    };
}

/// Every command linked into this image, in section order.
pub fn registry() -> &'static [Command] {
    extern "C" {
        #[cfg_attr(target_os = "macos", link_name = "\x01section$start$__DATA$thyra_commands")]
        static __thyra_commands_start: u8;
        #[cfg_attr(target_os = "macos", link_name = "\x01section$end$__DATA$thyra_commands")]
        static __thyra_commands_end: u8;
    }
    unsafe {
        let start = core::ptr::addr_of!(__thyra_commands_start) as usize;
        let end = core::ptr::addr_of!(__thyra_commands_end) as usize;
        core::slice::from_raw_parts(
            start as *const Command,
            (end - start) / core::mem::size_of::<Command>(),
        )
    }
}

#[cfg(test)]
mod tests {
    // The linker-section walk must work on the host too: proof that the
    // Mach-O section spelling and ld64's bounds symbols agree.
    crate::command!("host-test-probe", "exists only to be found", |_| {});

    #[test]
    fn a_registered_command_is_found_by_the_section_walk() {
        let found = crate::registry().iter().any(|c| c.name == "host-test-probe");
        assert!(found, "command section walk found nothing on the host");
    }
}
