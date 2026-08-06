//! Minimal global console.
//!
//! The platform registers a byte-output function before calling
//! [`crate::main`], so output works from the first line of boot.
//!
//! The hook is a plain atomic function pointer and output is **not
//! serialised between cores**. On an SMP image two cores printing at
//! once can interleave within a line. Machine-readable output
//! therefore carries stable identifiers rather than relying on line
//! integrity (see the validation suite's TEST and MEASURE lines). On
//! AMP parts the peer's output arrives through the shared log ring
//! instead, which is single-producer per side.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::ipc::Channel;

/// Console input: the platform's RX path (ISR or poll pump) pushes bytes,
/// the shell (or any task) reads them. Blocking reads ride the IPC
/// eventcount, so an RX interrupt wakes the reader immediately.
static STDIN: Channel<u8, 64> = Channel::new();

pub(crate) fn stdin_init() {
    STDIN.reset();
}

/// Feed one received byte (ISR-safe; drops on overflow).
pub fn stdin_push(b: u8) {
    let _ = STDIN.try_send(b);
}

/// Blocking read of one input byte.
pub fn stdin_read() -> u8 {
    STDIN.recv()
}

pub fn stdin_try_read() -> Option<u8> {
    STDIN.try_recv()
}

static PUTC: AtomicUsize = AtomicUsize::new(0);

/// Register the platform's byte-output routine (e.g. UART tx).
pub fn register(putc: fn(u8)) {
    PUTC.store(putc as usize, Ordering::Release);
}

struct Console;

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let raw = PUTC.load(Ordering::Acquire);
        if raw == 0 {
            return Ok(()); // no console yet: swallow output
        }
        // SAFETY: `raw` was stored from a valid `fn(u8)` in `register`.
        let putc: fn(u8) = unsafe { core::mem::transmute(raw) };
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
        Ok(())
    }
}

pub fn print(args: fmt::Arguments) {
    // Whole-line critical section: keeps thread and IRQ output from
    // interleaving mid-line. Cheap at this stage; becomes a real lock in M5.
    crate::sched::with_irqs_off(|| {
        let _ = Console.write_fmt(args);
    });
}

/// Emit pre-formatted bytes atomically (no newline translation), used by
/// the cross-core log pump, whose bytes already carry line endings.
pub fn emit_raw(bytes: &[u8]) {
    let raw = PUTC.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    // SAFETY: `raw` was stored from a valid `fn(u8)` in `register`.
    let putc: fn(u8) = unsafe { core::mem::transmute(raw) };
    crate::sched::with_irqs_off(|| {
        for &b in bytes {
            putc(b);
        }
    });
}

pub fn println(args: fmt::Arguments) {
    print(args);
    print(format_args!("\n"));
}

#[macro_export]
macro_rules! kprintln {
    ($($arg:tt)*) => { $crate::console::println(core::format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => { $crate::console::print(core::format_args!($($arg)*)) };
}
