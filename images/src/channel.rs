//! Typed cross-core IPC: a requester sends jobs, a worker computes and
//! replies, over two `Channel`s (one for requests, one for responses).
//!
//! Location transparency is the point: on the STM32H745 the channels live
//! in shared SRAM3 and the worker runs on the Cortex-M4; on QEMU (one
//! kernel, no shared region) the same code uses in-kernel statics and the
//! worker is just another thread on core 0.
//!
//! Expected output (H745; on QEMU both roles print c0):
//!
//! ```text
//! [req c0] job 1: is_prime(1000003)?
//! [wrk c1] job 1 → true, computed in N ticks
//! [req c0] job 1: true (roundtrip R ticks)
//! [req c0] all 4 results correct, typed IPC works
//! [req c0] 100 roundtrips in T ticks
//! ```

use thyra_kernel::prelude::*;

use thyra_platform::comm::{channels, is_prime, worker_placement, Job, Reply};

/// (candidate, expected primality), verified at the end.
const JOBS: [(u64, bool); 4] = [
    (1_000_003, true),
    (1_000_001, false), // 101 × 9901
    (999_999_937, true),
    (1_000_000_007, true),
];

#[task(name = "req", prio = 2, stack = 8192, on = core(0))]
fn req_main(_: usize) {
    let (jobs, replies) = channels();
    // Owning side: bring the channels up (peer blocks until then).
    jobs.reset();
    replies.reset();

    let mut all_ok = true;
    for (i, (n, expected)) in JOBS.iter().enumerate() {
        let id = i as u32 + 1;
        let t0 = timer::ticks();
        kprintln!("[req c{}] job {id}: is_prime({n})?", task::current_core());
        jobs.send(Job { id, n: *n });
        let reply = replies.recv();
        let roundtrip = timer::ticks().wrapping_sub(t0);
        kprintln!(
            "[req c{}] job {}: {} (roundtrip {roundtrip} ticks)",
            task::current_core(),
            reply.id,
            reply.is_prime
        );
        all_ok &= reply.id == id && reply.is_prime == *expected;
        sleep_ms(500);
    }
    kprintln!(
        "[req c{}] {}",
        task::current_core(),
        if all_ok {
            "all 4 results correct, typed IPC works"
        } else {
            "MISMATCH, IPC broken?!"
        }
    );

    // Throughput phase: 100 trivial roundtrips ride the doorbell.
    let t0 = timer::ticks();
    for i in 0..100u32 {
        jobs.send(Job { id: 1000 + i, n: 7 });
        let _ = replies.recv();
    }
    let dt = timer::ticks().wrapping_sub(t0);
    kprintln!("[req c{}] 100 roundtrips in {dt} ticks ({} ms)", task::current_core(), dt * 10);
}

#[task(name = "wrk", prio = 3, stack = 8192, on = worker_placement())]
fn wrk_main(_: usize) {
    let (jobs, replies) = channels();
    loop {
        let job = jobs.recv();
        let t0 = timer::ticks();
        let is_prime = is_prime(job.n);
        let cost = timer::ticks().wrapping_sub(t0);
        if job.id < 1000 {
            kprintln!("[wrk c{}] job {} → {is_prime}, computed in {cost} ticks", task::current_core(), job.id);
        }
        replies.send(Reply { id: job.id, is_prime, cost_ticks: cost });
    }
}
