//! `stacks`: the high-water mark of every thread's stack.
//!
//! A high-water mark, not a current depth: how deep the stack has EVER
//! been since the thread started. That is the number that decides
//! whether a stack size is safe, and the current depth is not.
//!
//! A thread with no figure at all is on the boot stack, which the
//! kernel did not allocate and cannot measure. It prints as a dash
//! rather than a zero: "not measured" and "never used a byte" would
//! otherwise look the same, and one of them would be alarming.

#![no_std]
#![no_main]

use core::fmt::Write;
use thyra_api::{Api, ThyraApi};

const MAX_SLOTS: u32 = 64;

// The loader passes a table it owns and keeps alive for the
// program's life; that is the entry point's contract, and the
// pointer is checked below before anything is read through it.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn app_main(raw: *const ThyraApi) -> i32 {
    // SAFETY: the loader passes the kernel's live table.
    let Ok(api) = (unsafe { Api::from_raw(raw) }) else {
        return 1;
    };
    let slots = api.sys_info().max_threads.min(MAX_SLOTS);
    let _ = writeln!(
        api.out(),
        "\x1b[7m  {:>2} {:<20} {}\x1b[0m",
        "id",
        "name",
        "stack used/total"
    );
    for i in 0..slots {
        let Some(t) = api.thread_info(i) else { continue };
        let name = t.name();
        let mut out = api.out();
        if t.stack_len > 0 {
            let (used, total) = (t.stack_used, t.stack_len);
            let _ = writeln!(out, "  {i:>2} {name:<20} {used:>5}/{total} bytes");
        } else {
            let _ = writeln!(out, "  {i:>2} {name:<20}     -/- (boot stack)");
        }
    }
    0
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
