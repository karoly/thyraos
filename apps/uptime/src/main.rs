//! `uptime`: how long this board has been up.
//!
//! One ABI call carries the whole answer, which is why this is the
//! smallest program that still has something to say. It prints the
//! ticks as well as the seconds, because a tick count that is not
//! advancing at the rate it claims is a real fault and the seconds
//! alone would hide it.

#![no_std]
#![no_main]

use core::fmt::Write;
use thyra_api::{Api, ThyraApi};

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
    let s = api.sys_info();
    // A zero rate would divide by zero. The kernel does not report
    // one, but this is the print that would be read while working out
    // why a clock had stopped, so it prints rather than faults.
    let secs = s.ticks / s.tick_hz.max(1);
    let _ = writeln!(api.out(), "up {secs} s ({} ticks at {} Hz)", s.ticks, s.tick_hz);
    0
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
