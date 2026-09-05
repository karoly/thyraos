//! Scheduling decisions, observed through the fake arch adapter.
//! Each case mirrors a category of the on-board suite (001..018) that
//! does not depend on a real switch or on measured time.

use super::{fake_arch, harness, spawn, tick, try_spawn};
use crate::sched::testing::{force_state, set_current, state_of};
use crate::sched::{self, SpawnError, State, ThreadId, MAX_THREADS};
use crate::sync::Mutex;
use std::vec::Vec;

fn current() -> usize {
    sched::current().index()
}

#[test]
fn spawning_a_more_urgent_thread_preempts_at_once() {
    let _h = harness();
    let a = spawn("a", 5);
    assert_eq!(current(), a.index());
    assert_eq!(state_of(a.index()), State::Running);
    assert_eq!(state_of(0), State::Ready, "idle goes back to the ready set");
    assert_eq!(fake_arch::switches(), 1);
    assert!(sched::ready_mask_sane());
}

#[test]
fn spawning_a_less_urgent_thread_only_readies_it() {
    let _h = harness();
    let a = spawn("a", 3);
    let b = spawn("b", 5);
    assert_eq!(current(), a.index());
    assert_eq!(state_of(b.index()), State::Ready);
    assert_eq!(fake_arch::switches(), 1, "the second spawn pended nothing");
}

#[test]
fn readying_an_equal_priority_thread_hands_the_cpu_over() {
    // Observed, not necessarily intended: `pick` walks from the slot
    // after the current one, so a newly readied thread of EQUAL
    // priority wins the tie and the current thread loses the rest of
    // its slice. The board suite passes with this; the case pins it
    // so a change to the policy is a deliberate one.
    let _h = harness();
    let a = spawn("a", 5);
    let b = spawn("b", 5);
    assert_eq!(current(), b.index());
    assert_eq!(state_of(a.index()), State::Ready);
    assert_eq!(fake_arch::switches(), 2);
}

#[test]
fn a_tick_rotates_equal_priorities_round_robin() {
    let _h = harness();
    let a = spawn("a", 5);
    let b = spawn("b", 5);
    let first = current();
    let other = if first == a.index() { b.index() } else { a.index() };
    tick();
    assert_eq!(current(), other);
    tick();
    assert_eq!(current(), first);
    assert!(sched::ready_mask_sane());
}

#[test]
fn sleep_parks_the_thread_until_its_tick() {
    let _h = harness();
    let a = spawn("a", 5);
    sched::sleep(2);
    assert_eq!(state_of(a.index()), State::Sleeping);
    assert_eq!(current(), 0, "idle runs while a sleeps");
    tick();
    assert_eq!(current(), 0, "one tick is too early");
    tick();
    assert_eq!(current(), a.index(), "the deadline tick wakes and dispatches a");
}

#[test]
fn kill_refuses_idle_the_caller_a_blocked_thread_and_a_lock_holder() {
    let _h = harness();
    assert!(sched::kill(ThreadId::from_index(0)).is_err(), "idle");

    let a = spawn("a", 5);
    assert!(sched::kill(a).is_err(), "the calling thread");

    let b = spawn("b", 7);
    force_state(b.index(), State::Blocked);
    assert_eq!(sched::kill(b), Err("blocked on a resource; refusing"));

    let c = spawn("c", 7);
    let m = Mutex::new(());
    set_current(c.index());
    let guard = m.lock();
    set_current(a.index());
    assert_eq!(sched::kill(c), Err("holds a mutex; refusing"));
    set_current(c.index());
    drop(guard);
    assert!(sched::ready_mask_sane());
}

#[test]
fn kill_of_a_ready_thread_frees_its_slot() {
    let _h = harness();
    let _a = spawn("a", 3);
    let b = spawn("b", 5);
    assert_eq!(sched::kill(b), Ok(()));
    assert_eq!(state_of(b.index()), State::Free);
    assert!(sched::ready_mask_sane());
}

#[test]
fn join_reaps_an_exited_thread() {
    let _h = harness();
    let _a = spawn("a", 3);
    let b = spawn("b", 5);
    force_state(b.index(), State::Exited);
    sched::join(b);
    assert_eq!(state_of(b.index()), State::Free);
    assert!(sched::try_reap(b), "a free slot reaps as already done");
}

#[test]
fn the_thread_table_reports_exhaustion() {
    let _h = harness();
    let _pin = spawn("pin", 0);
    let mut spawned = 1;
    loop {
        match try_spawn("filler", 9) {
            Ok(_) => spawned += 1,
            Err(SpawnError::NoFreeSlot) => break,
            Err(e) => panic!("unexpected {e:?}"),
        }
    }
    assert_eq!(spawned, MAX_THREADS - 1, "every slot but idle's");
}

#[test]
fn the_ready_mask_agrees_with_the_table_after_churn() {
    let _h = harness();
    // Nothing outranks the pin, so the test keeps speaking as it.
    let _pin = spawn("pin", 0);
    let mut live: Vec<ThreadId> = Vec::new();
    let mut seed = 0x2545_f491u32;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for _ in 0..400 {
        match rnd() % 5 {
            0 | 1 => {
                if let Ok(t) = try_spawn("w", 1 + (rnd() % 8) as u8) {
                    live.push(t);
                }
            }
            2 => {
                if !live.is_empty() {
                    let t = live.swap_remove(rnd() as usize % live.len());
                    assert_eq!(sched::kill(t), Ok(()));
                }
            }
            3 => {
                if !live.is_empty() {
                    let t = live[rnd() as usize % live.len()];
                    force_state(t.index(), State::Sleeping);
                }
            }
            _ => {
                if !live.is_empty() {
                    let t = live[rnd() as usize % live.len()];
                    force_state(t.index(), State::Ready);
                }
            }
        }
        assert!(sched::ready_mask_sane());
    }
}
