//! The blocking-loop contract, one pass at a time. `WaitSet::step` is
//! driven directly: the host never suspends a thread, so a case parks
//! a slot, changes the world, and asks for the next pass itself.

use super::{fake_arch, harness, spawn, tick};
use crate::sched::testing::{join_set, set_current, state_of};
use crate::sched::{self, Cs, State};
use crate::sync::Semaphore;
use crate::timer;
use crate::waitset::{Step, WaitSet};
use core::cell::Cell;

fn never(_: &mut Cs) -> Option<()> {
    None
}

/// One pass as `slot`, with a condition that is false: the slot parks.
fn park(set: &WaitSet, slot: usize, deadline: Option<u32>) {
    set_current(slot);
    let r = sched::with_irqs_off(|cs| set.step(cs, deadline, &mut never));
    assert!(matches!(r, Step::Retry));
    assert_eq!(state_of(slot), State::Blocked);
}

/// One pass as `slot`, with `cond`.
fn pass<T>(set: &WaitSet, slot: usize, deadline: Option<u32>, mut cond: impl FnMut(&mut Cs) -> Option<T>) -> Step<T> {
    set_current(slot);
    sched::with_irqs_off(|cs| set.step(cs, deadline, &mut cond))
}

fn wake_one(set: &WaitSet) -> Option<usize> {
    sched::with_irqs_off(|cs| set.wake_one(cs))
}

#[test]
fn wake_one_picks_the_most_urgent_waiter_timed_or_not() {
    let _h = harness();
    let pin = spawn("pin", 0);
    let a = spawn("a", 5);
    let b = spawn("b", 3);
    let c = spawn("c", 7);
    let set = WaitSet::new();
    park(&set, a.index(), None);
    park(&set, b.index(), Some(timer::ticks() + 100));
    park(&set, c.index(), None);
    set_current(pin.index());

    assert_eq!(wake_one(&set), Some(b.index()), "the timed one, being most urgent");
    assert_eq!(state_of(b.index()), State::Ready);
    assert_eq!(state_of(a.index()), State::Blocked);
    assert_eq!(wake_one(&set), Some(a.index()));
    assert_eq!(wake_one(&set), Some(c.index()));
    assert_eq!(wake_one(&set), None);
    assert!(set.is_empty());
    assert!(sched::ready_mask_sane());
}

#[test]
fn wake_all_readies_everyone_and_reschedules_once() {
    let _h = harness();
    // The pin is the least urgent so the wake produces a visible switch.
    let pin = spawn("pin", 9);
    let a = spawn("a", 5);
    let b = spawn("b", 3);
    let c = spawn("c", 7);
    let set = WaitSet::new();
    park(&set, a.index(), None);
    park(&set, b.index(), Some(timer::ticks() + 100));
    park(&set, c.index(), None);
    set_current(pin.index());

    let before = fake_arch::switches();
    let n = sched::with_irqs_off(|cs| set.wake_all(cs));
    assert_eq!(n, 3);
    assert_eq!(fake_arch::switches(), before + 1, "one dispatch, not one per waiter");
    assert_eq!(sched::current().index(), b.index(), "the most urgent runs");
    for t in [a, c] {
        assert_eq!(state_of(t.index()), State::Ready);
    }
    assert!(set.is_empty());
}

#[test]
fn the_deadline_tick_readies_a_timed_waiter_and_its_next_pass_times_out() {
    let _h = harness();
    let pin = spawn("pin", 0);
    let a = spawn("a", 5);
    let set = WaitSet::new();
    park(&set, a.index(), Some(timer::ticks() + 2));
    set_current(pin.index());

    tick();
    assert_eq!(state_of(a.index()), State::Blocked, "one tick is too early");
    tick();
    assert_eq!(state_of(a.index()), State::Ready);
    assert!(set.is_empty(), "the tick removed the bit");

    let r = pass(&set, a.index(), Some(timer::ticks()), never);
    assert!(matches!(r, Step::TimedOut));
    assert!(set.is_empty());
}

#[test]
fn a_token_landing_on_the_deadline_tick_is_taken_not_lost() {
    let _h = harness();
    let pin = spawn("pin", 0);
    let a = spawn("a", 5);
    let set = WaitSet::new();
    let token = Cell::new(false);
    let deadline = timer::ticks() + 1;
    park(&set, a.index(), Some(deadline));
    set_current(pin.index());

    token.set(true); // arrives with the same tick that ends the wait
    tick();
    assert_eq!(state_of(a.index()), State::Ready);
    let r = pass(&set, a.index(), Some(deadline), |_| token.get().then_some(()));
    assert!(matches!(r, Step::Done(())), "condition is checked before the deadline");
}

#[test]
fn a_wake_between_passes_is_not_lost() {
    let _h = harness();
    let pin = spawn("pin", 0);
    let a = spawn("a", 5);
    let set = WaitSet::new();
    let ready = Cell::new(false);
    park(&set, a.index(), None);
    set_current(pin.index());

    ready.set(true);
    assert_eq!(wake_one(&set), Some(a.index()));
    let r = pass(&set, a.index(), None, |_| ready.get().then_some(()));
    assert!(matches!(r, Step::Done(())));
    assert!(set.is_empty());
}

#[test]
fn a_spurious_pass_re_parks_without_leaving_a_second_bit() {
    let _h = harness();
    let pin = spawn("pin", 0);
    let a = spawn("a", 5);
    let set = WaitSet::new();
    park(&set, a.index(), None);
    set_current(pin.index());
    assert_eq!(wake_one(&set), Some(a.index()));
    // Woken, but the condition is still false: park again.
    park(&set, a.index(), None);
    set_current(pin.index());
    assert_eq!(wake_one(&set), Some(a.index()));
    assert_eq!(wake_one(&set), None, "exactly one bit per parked thread");
}

#[test]
fn killing_a_timed_waiter_removes_it_from_its_set() {
    let _h = harness();
    let pin = spawn("pin", 0);
    let a = spawn("a", 5);
    let set = WaitSet::new();
    park(&set, a.index(), Some(timer::ticks() + 3));
    set_current(pin.index());

    assert_eq!(sched::kill(a), Ok(()));
    assert_eq!(state_of(a.index()), State::Free);
    assert!(set.is_empty());
    for _ in 0..5 {
        tick(); // the deadline passing must not touch a free slot
    }
    assert_eq!(state_of(a.index()), State::Free);
    assert_eq!(wake_one(&set), None);
    assert!(sched::ready_mask_sane());
}

#[test]
fn killing_an_untimed_waiter_removes_it_from_its_set() {
    let _h = harness();
    let pin = spawn("pin", 0);
    let a = spawn("a", 5);
    let set = WaitSet::new();
    park(&set, a.index(), None);
    set_current(pin.index());

    assert_eq!(sched::kill(a), Ok(()));
    assert!(set.is_empty());
    let d = spawn("d", 5); // very likely recycles a's slot
    assert_eq!(wake_one(&set), None, "a fresh occupant of the slot is nobody's waiter");
    assert_eq!(state_of(d.index()), State::Ready);
}

#[test]
fn killing_a_join_waiter_leaves_the_joinee_nothing_to_wake() {
    let _h = harness();
    let pin = spawn("pin", 0);
    let a = spawn("a", 5);
    let b = spawn("b", 7);
    park(join_set(b.index()), a.index(), None);
    set_current(pin.index());

    assert_eq!(sched::kill(a), Ok(()));
    assert!(join_set(b.index()).is_empty());
    assert_eq!(sched::kill(b), Ok(()), "b's end readies no dead joiner");
    assert_eq!(state_of(a.index()), State::Free);
    assert!(sched::ready_mask_sane());
}

#[test]
fn semaphore_release_wakes_the_most_urgent_waiter_even_when_timed() {
    let _h = harness();
    let pin = spawn("pin", 0);
    let a = spawn("a", 5);
    let b = spawn("b", 3);
    let sem = Semaphore::new(0);
    park(sem.waiters(), a.index(), None);
    park(sem.waiters(), b.index(), Some(timer::ticks() + 50));
    set_current(pin.index());

    sem.release();
    assert_eq!(state_of(b.index()), State::Ready, "timed, but first by priority");
    assert_eq!(state_of(a.index()), State::Blocked);
    assert!(sem.try_acquire(), "no handoff: the permit is credited, not given");
}
