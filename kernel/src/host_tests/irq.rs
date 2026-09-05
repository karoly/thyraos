//! The kernel-owned half of interrupt dispatch: the handler table's
//! orphan policy, the bracket, and the tick.

use super::{fake_arch, harness, harness_with, spawn};
use crate::irq::{self, HandlerTable, TickSource};
use crate::sched::testing::set_current;
use crate::sched::{self, Cs};
use crate::waitset::{Step, WaitSet};
use core::sync::atomic::{AtomicUsize, Ordering};

static RAN: AtomicUsize = AtomicUsize::new(0);
static RAN_IN_IRQ: AtomicUsize = AtomicUsize::new(0);
static MASKED: AtomicUsize = AtomicUsize::new(usize::MAX);
static REARMED: AtomicUsize = AtomicUsize::new(0);

fn owner() {
    RAN.fetch_add(1, Ordering::Relaxed);
    if sched::in_irq() {
        RAN_IN_IRQ.fetch_add(1, Ordering::Relaxed);
    }
}

fn mask(line: usize) {
    MASKED.store(line, Ordering::Relaxed);
}

fn rearm() {
    REARMED.fetch_add(1, Ordering::Relaxed);
}

fn fresh() -> super::Harness {
    let h = harness();
    RAN.store(0, Ordering::Relaxed);
    RAN_IN_IRQ.store(0, Ordering::Relaxed);
    MASKED.store(usize::MAX, Ordering::Relaxed);
    REARMED.store(0, Ordering::Relaxed);
    h
}

#[test]
fn an_unowned_line_is_masked_and_reported_once() {
    let _h = fresh();
    let table: HandlerTable<8> = HandlerTable::new("test line");
    assert!(!table.dispatch(5, mask));
    assert_eq!(MASKED.load(Ordering::Relaxed), 5);
    assert_eq!(RAN.load(Ordering::Relaxed), 0);
    assert!(!table.set(8, owner), "outside the table is refused");
}

#[test]
fn an_owned_line_runs_its_handler_inside_the_bracket() {
    let _h = fresh();
    let table: HandlerTable<8> = HandlerTable::new("test line");
    assert!(table.set(3, owner));
    assert_eq!(table.get(3).map(|f| f as usize), Some(owner as usize));
    irq::handler(|| {
        assert!(table.dispatch(3, mask));
    });
    assert_eq!(RAN.load(Ordering::Relaxed), 1);
    assert_eq!(RAN_IN_IRQ.load(Ordering::Relaxed), 1, "the handler saw handler context");
    assert_eq!(MASKED.load(Ordering::Relaxed), usize::MAX);
    assert!(!sched::in_irq(), "the bracket closed");
}

#[test]
fn nested_brackets_leave_no_handler_context_behind() {
    let _h = fresh();
    irq::handler(|| {
        assert!(sched::in_irq());
        irq::handler(|| assert!(sched::in_irq()));
        assert!(sched::in_irq(), "still inside the outer one");
    });
    assert!(!sched::in_irq());
}

#[test]
fn the_tick_rearms_first_and_advances_the_clock() {
    let _h = fresh();
    let src = TickSource { rearm };
    let before = crate::timer::ticks();
    irq::handler(|| irq::tick(&src));
    assert_eq!(REARMED.load(Ordering::Relaxed), 1);
    assert_eq!(crate::timer::ticks(), before + 1);
}

fn never(_: &mut Cs) -> Option<()> {
    None
}

#[test]
fn a_wake_inside_the_bracket_switches_only_at_the_tail() {
    // Direct-switch model: the rule exists for it, and the host adapter
    // can report it because the switch itself stays a recorded no-op.
    let _h = harness_with(fake_arch::API_DIRECT);
    let a = spawn("a", 5);
    let b = spawn("b", 3);
    let set = WaitSet::new();
    set_current(b.index());
    let r = sched::with_irqs_off(|cs| set.step(cs, None, &mut never));
    assert!(matches!(r, Step::Retry));
    set_current(a.index());
    let before = fake_arch::switches();

    irq::handler(|| {
        sched::with_irqs_off(|cs| set.wake_one(cs));
        assert_eq!(sched::current().index(), a.index(), "no switch mid-handler");
        assert_eq!(fake_arch::switches(), before);
    });
    assert_eq!(sched::current().index(), b.index(), "the tail dispatched the woken thread");
    assert_eq!(fake_arch::switches(), before + 1);
}
