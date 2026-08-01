//! Thread lifecycle: tasks that finish, a supervisor that joins them, and
//! slot + stack recycling via `Task::release`.
//!
//! A task exits by simply returning from its entry function. `join` blocks
//! until the target exits and reaps its TCB; `release()` then makes the
//! `Task` slot (and its stack) safely reusable — it refuses until the
//! thread is provably gone.
//!
//! Expected output:
//!
//! ```text
//! [worker 50] running for 50 ticks
//! [worker 100] running for 100 ticks
//! [super] all workers joined at tick ~100
//! [super] respawned into slot 2 (recycled: true)
//! [worker 30] running for 30 ticks
//! [super] done — lifecycle complete
//! ```

use thyra_kernel::prelude::*;

static W1: Task<8192> = Task::new();
static W2: Task<8192> = Task::new();

fn worker(life_ticks: usize) {
    kprintln!("[worker {life_ticks}] running for {life_ticks} ticks");
    sleep(life_ticks as u32);
    // Returning = exiting.
}

#[task(name = "super", prio = 2, stack = 8192, on = core(0))]
fn super_main(_: usize) {
    let w1 = W1.spawn_arg("worker", 3, worker, 50).unwrap();
    let w2 = W2.spawn_arg("worker", 3, worker, 100).unwrap();
    sched::join(w1);
    sched::join(w2);
    kprintln!("[super] all workers joined at tick {}", timer::ticks());

    // Joined => release() succeeds and the slot + stack may be reused.
    assert!(W1.release() && W2.release());
    let w3 = W1.spawn_arg("worker", 3, worker, 30).unwrap();
    kprintln!("[super] respawned into slot {w3} (recycled: {})", w3 == w1 || w3 == w2);
    sched::join(w3);
    kprintln!("[super] done — lifecycle complete");
}
