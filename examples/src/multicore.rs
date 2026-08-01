//! Placement-annotated task table across priorities and cores.
//!
//! Each kernel instance spawns only the tasks whose `on:` placement
//! matches — on an AMP part (STM32H745) that is how a task lands on the
//! CM7 vs the CM4; under SMP the same annotation becomes the scheduler's
//! affinity mask (M5).
//!
//! Expected console output on the H745 (QEMU targets show only c0):
//!
//! ```text
//! [a prio2 c0] tick 71          a sleeps 70 ticks, b 110: they drift apart
//! [b prio2 c0] tick 111
//! [hi prio1 c0] woke and preempted at tick 301
//! [m4 prio2 c1] hello from the Cortex-M4, tick 131
//! ```

use thyra_kernel::prelude::*;

#[task(name = "a", prio = 2, stack = 8192, on = core(0))]
fn a_main(_: usize) {
    loop {
        kprintln!("[a prio2 c{}] tick {}", task::current_core(), timer::ticks());
        sleep(70);
    }
}

#[task(name = "b", prio = 2, stack = 8192, on = core(0))]
fn b_main(_: usize) {
    loop {
        kprintln!("[b prio2 c{}] tick {}", task::current_core(), timer::ticks());
        sleep(110);
    }
}

#[task(name = "hi", prio = 1, stack = 8192, on = core(0))]
fn hi_main(_: usize) {
    loop {
        sleep(300);
        kprintln!(
            "[hi prio1 c{}] woke and preempted at tick {}",
            task::current_core(),
            timer::ticks()
        );
    }
}

// "any core of cluster 1" — on the H745 that's the CM4; on a big.LITTLE
// part it would be e.g. the low-power cluster.
#[task(name = "m4", prio = 2, stack = 8192, on = cluster(1))]
fn m4_main(_: usize) {
    loop {
        kprintln!(
            "[m4 prio2 c{}] hello from the Cortex-M4, tick {}",
            task::current_core(),
            timer::ticks()
        );
        sleep(130);
    }
}
