//! The smallest ThyraOS program: one task that counts, prints, and sleeps.
//!
//! Expected console output (1 line per second, plus kernel heartbeats):
//!
//! ```text
//! [hello c0] count 1, tick 101
//! [hello c0] count 2, tick 201
//! ```
//!
//! A placement describes one task, so `core(0)` gives one line per
//! second wherever it runs. To occupy a second core, declare a second
//! task — `hello_peer` below runs on cluster 1, which exists only on AMP
//! parts (the STM32H745's CM4), so those boards print `c0` and `c1`.

use thyra_kernel::prelude::*;

#[task(prio = 2, stack = 8192, on = core(0))]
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

/// The same body on the AMP peer, to show that a second core needs a
/// second task rather than a wider placement.
#[task(name = "hello-peer", prio = 2, stack = 8192, on = cluster(1))]
fn hello_peer() {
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
