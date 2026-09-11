//! `echo`: print the rest of the line.
//!
//! The first command to leave the shell, and small enough that what it
//! proves is easy to see: a program is handed the words that followed
//! its name, writes them, and says it worked. Everything larger that
//! follows uses the same three things.

#![no_std]
#![no_main]

use thyra_api::{Api, ThyraApi};

/// The longest line this will echo. A command line, not a document;
/// the loader's own limit is the same order, and anything past it is
/// truncated rather than refused, which is what a person watching the
/// output would rather have.
const MAX: usize = 64;

// The loader passes a table it owns and keeps alive for the
// program's life; that is the entry point's contract, and the
// pointer is checked below before anything is read through it.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn app_main(raw: *const ThyraApi) -> i32 {
    // SAFETY: the loader passes the kernel's live table.
    let Ok(api) = (unsafe { Api::from_raw(raw) }) else {
        // Too old a kernel to have `args`, so there is nothing to
        // print and no way to say so except the status.
        return 1;
    };
    let mut buf = [0u8; MAX];
    api.print(api.args(&mut buf));
    api.print("\n");
    0
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
