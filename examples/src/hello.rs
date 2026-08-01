//! The smallest ThyraOS program: one task that counts, prints, and sleeps.
//!
//! Expected console output (1 line per second, plus kernel heartbeats):
//!
//! ```text
//! [hello c0] count 1, tick 101
//! [hello c0] count 2, tick 201
//! ```
//!
//! No `on =` placement is given, so this defaults to `Placement::Any`: on an AMP
//! part (STM32H745) BOTH cores run their own copy — you'll see `c0` and
//! `c1` lines. Use `on:` with `Core`/`Cluster` to pin.

use thyra_kernel::prelude::*;

#[task(prio = 2, stack = 8192)]
fn hello() {
    // Drift-free 1 Hz: deadlines advance by exact intervals, so the tick
    // column stays a perfect arithmetic sequence no matter how long the
    // printing takes. (A naive `loop { work; sleep_ms(1000) }` would drift
    // by the work's duration every cycle.)
    let mut second = Periodic::every_ms(1000);
    let mut count = 0u32;
    loop {
        second.wait();
        count += 1;
        kprintln!(
            "[hello c{}] count {count}, tick {}",
            task::current_core(),
            timer::ticks()
        );
    }
}
