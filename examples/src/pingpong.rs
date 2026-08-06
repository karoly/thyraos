//! Two tasks handing a token back and forth through an atomic, with one entry
//! function, two identities via stacked `#[task]` attributes.
//!
//! Expected console output (2 Hz rally):
//!
//! ```text
//! [ping c0] rally 1
//! [pong c0] rally 2
//! ```
//!
//! Until channels feel right for the job, an `AtomicUsize` is the leanest
//! shared-state primitive: `TOKEN` says whose turn it is, and the waiting
//! task `yield_now()`s: it stays runnable but donates its slice.

use core::sync::atomic::{AtomicUsize, Ordering};

use thyra_kernel::prelude::*;

/// Whose turn: 0 = ping, 1 = pong.
static TOKEN: AtomicUsize = AtomicUsize::new(0);
static RALLIES: AtomicUsize = AtomicUsize::new(0);

// One function, two tasks: stacked attributes with name/arg overrides.
// Pinned to core 0 so an AMP part plays exactly one game.
#[task(name = "ping", prio = 2, stack = 8192, arg = 0, on = core(0))]
#[task(name = "pong", prio = 2, stack = 8192, arg = 1, on = core(0))]
fn player(me: usize) {
    let name = if me == 0 { "ping" } else { "pong" };
    loop {
        while TOKEN.load(Ordering::Acquire) != me {
            yield_now();
        }
        let rally = RALLIES.fetch_add(1, Ordering::Relaxed) + 1;
        kprintln!("[{name} c{}] rally {rally}", task::current_core());
        sleep_ms(500);
        TOKEN.store(1 - me, Ordering::Release);
    }
}
