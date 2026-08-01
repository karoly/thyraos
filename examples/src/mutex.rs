//! Priority inheritance in action — the Mars Pathfinder scenario, survived.
//!
//! Three tasks and one mutex: LOW (prio 4) holds the lock while working,
//! MID (prio 3) hogs the CPU, HI (prio 2) wants the lock. Priority
//! inheritance boosts LOW past MID so HI waits ~100 ticks instead of 400+.
//!
//! Expected output:
//!
//! ```text
//! [low ] locked (prio 4), working 200 ticks
//! [mid ] hog starts (prio 3)
//! [hi  ] wants the lock at tick ~100
//! [low ] boosted to prio 2 while holding the lock
//! [low ] unlocking
//! [hi  ] got the lock after ~100 ticks — priority inheritance works
//! [mid ] hog ends
//! ```

use thyra_kernel::prelude::*;

static LOCK: Mutex<u32> = Mutex::new(0);

/// Preemptible busy work for `n` ticks (no sleeping — that's the point).
fn busy(n: u32) {
    let end = timer::ticks().wrapping_add(n);
    while (timer::ticks().wrapping_sub(end) as i32) < 0 {
        core::hint::spin_loop();
    }
}

#[task(name = "low", prio = 4, stack = 8192, on = core(0))]
fn low_main(_: usize) {
    let mut guard = LOCK.lock();
    *guard += 1;
    kprintln!("[low ] locked (prio {}), working 200 ticks", sched::current_prio());
    busy(100);
    // By now HI has blocked on the lock: inheritance should show here.
    kprintln!("[low ] boosted to prio {} while holding the lock", sched::current_prio());
    busy(100);
    kprintln!("[low ] unlocking");
    drop(guard);
    kprintln!("[low ] back to prio {}", sched::current_prio());
}

#[task(name = "mid", prio = 3, stack = 8192, on = core(0))]
fn mid_main(_: usize) {
    sleep(50);
    kprintln!("[mid ] hog starts (prio {})", sched::current_prio());
    busy(400);
    kprintln!("[mid ] hog ends");
}

#[task(name = "hi", prio = 2, stack = 8192, on = core(0))]
fn hi_main(_: usize) {
    sleep(100);
    let t0 = timer::ticks();
    kprintln!("[hi  ] wants the lock at tick {t0}");
    let guard = LOCK.lock();
    let waited = timer::ticks().wrapping_sub(t0);
    kprintln!(
        "[hi  ] got the lock after {waited} ticks — {}",
        if waited < 250 {
            "priority inheritance works"
        } else {
            "TOO SLOW: inheritance failed?!"
        }
    );
    drop(guard);
}
