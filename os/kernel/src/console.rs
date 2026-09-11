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

use crate::hook::AtomicHook;
use crate::ipc::Channel;

/// Console input: the platform's RX path (ISR or poll pump) pushes bytes,
/// the shell (or any task) reads them. Blocking reads ride the IPC
/// eventcount, so an RX interrupt wakes the reader immediately.
/// Console input, buffered between the receive interrupt and whoever
/// is reading.
///
/// 512 bytes, not the 64 it began with. Sixty-four is smaller than one
/// pasted line and far smaller than one packet of a file transfer, and
/// the ISR drops what will not fit: on the Pico-Pi, scripted input had
/// to be paced at about 8 ms a character or characters went missing,
/// which is this buffer overflowing rather than anything about that
/// board. A reader that pauses to write a flash sector, as `recv`
/// does, needs the margin even more.
#[cfg(not(feature = "tiny"))]
static STDIN: Channel<u8, 512> = Channel::new();
/// A part with kilobytes of RAM buffers one line, not one paste. What
/// overruns is dropped at the producer, as it is at any size.
#[cfg(feature = "tiny")]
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

static PUTC: AtomicHook<fn(u8)> = AtomicHook::new();

/// Register the platform's byte-output routine (e.g. UART tx).
pub fn register(putc: fn(u8)) {
    PUTC.set(putc);
}

struct Console;

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let Some(putc) = PUTC.get() else {
            return Ok(()); // no console yet: swallow output
        };
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
        Ok(())
    }
}

/// Held by a thread for the length of one line, so two threads cannot
/// interleave mid-line.
///
/// A lock and not a critical section, because the difference is the
/// difference between a working clock and a broken one. Masking
/// interrupts for the length of a write means masking them for as long
/// as the UART takes to accept it: a full `top` frame is thousands of
/// characters, and MEASURED on the FRDM-MCXN947 the board lost 1.3
/// seconds of its 100 Hz tick over twenty seconds of `top` refreshing.
/// Sleeping threads then woke late by however much of a line had been
/// in flight, which showed up as a program blinking an LED at visibly
/// uneven intervals.
///
/// Interrupts stay on inside it. A thread writing a line can be
/// preempted and the tick keeps counting; what it cannot be is
/// interleaved with another thread's line.
static LINE: crate::sync::Mutex<()> = crate::sync::Mutex::new(());

pub fn print(args: fmt::Arguments) {
    // Interrupt context, a panic, or before the scheduler runs: there
    // is no thread to block and nothing to block behind, so write
    // straight out. Brief masking keeps it from landing inside a
    // thread's character rather than between two.
    // Interrupt context, a panic inside a line this thread is already
    // writing, or before the scheduler runs: nothing to block on, and
    // taking the lock would be a self-deadlock or a panic inside a
    // panic. Brief masking keeps it from landing inside a character
    // rather than between two.
    if crate::sched::in_irq() || !crate::sched::started() || LINE.held_by_current() {
        crate::sched::with_irqs_off(|_| {
            let _ = Console.write_fmt(args);
        });
        return;
    }
    let _line = LINE.lock();
    let _ = Console.write_fmt(args);
}

/// Emit pre-formatted bytes atomically (no newline translation), used by
/// the cross-core log pump, whose bytes already carry line endings.
pub fn emit_raw(bytes: &[u8]) {
    let Some(putc) = PUTC.get() else {
        return;
    };
    if crate::sched::in_irq() || !crate::sched::started() || LINE.held_by_current() {
        return crate::sched::with_irqs_off(|_| {
            for &b in bytes {
                putc(b);
            }
        });
    }
    let _line = LINE.lock();
    for &b in bytes {
        putc(b);
    }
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
