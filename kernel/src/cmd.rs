//! The shell command registry: the [`Command`] type, the [`command!`]
//! macro that self-registers one into a linker section, and the walk
//! over that section.
//!
//! Always compiled, even without the interactive `shell` feature: a
//! command is just a `(name, help, fn)` in a linker section, and
//! placing one costs nothing at runtime. This lets any crate (a
//! board's device bring-up, an application) declare commands
//! unconditionally; the interactive session that runs them lives in
//! [`crate::shell`] and IS gated. Without a shell the entries are
//! harmless dead data.

/// A registered shell command (placed in the `.thyra_commands` linker
/// section by [`crate::command!`]).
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
            static COMMAND: $crate::cmd::Command = $crate::cmd::Command {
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
