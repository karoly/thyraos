//! The registry's block handle against a scripted driver: what a board
//! used to hand-copy, fenced once. The fake's `up` and its operations
//! read their fate from statics, because `LazyBlock` takes a plain fn.

use super::harness;
use crate::dev::{self, Block, LazyBlock};
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use thyra_hal::{BlockDevice, BlockError, BusError};

const OK: u8 = 0;
const TIMEOUT: u8 = 1;
const CRC: u8 = 2;

/// How many times `up` ran since the last reset.
static UPS: AtomicUsize = AtomicUsize::new(0);
/// Bring-up failures still owed, and their kind.
static UP_FAILS: AtomicUsize = AtomicUsize::new(0);
static UP_FAIL_KIND: AtomicU8 = AtomicU8::new(TIMEOUT);
/// The next block operation's fate (consumed by that operation).
static NEXT: AtomicU8 = AtomicU8::new(OK);

#[derive(Debug)]
struct FakeErr(u8);

impl BlockError for FakeErr {
    fn is_timeout(&self) -> bool {
        self.0 == TIMEOUT
    }
}

struct FakeDisk;

/// The driver reports its own class, as the real ones do.
fn fate() -> Result<(), BusError> {
    match NEXT.swap(OK, Ordering::Relaxed) {
        OK => Ok(()),
        kind => Err(thyra_hal::to_bus_error(FakeErr(kind))),
    }
}

impl BlockDevice for FakeDisk {
    fn read_block(&mut self, _lba: u32, _buf: &mut [u8; 512]) -> Result<(), BusError> {
        fate()
    }
    fn write_block(&mut self, _lba: u32, _buf: &[u8; 512]) -> Result<(), BusError> {
        fate()
    }
    fn blocks(&mut self) -> u32 {
        4096
    }
}

fn up() -> Result<FakeDisk, FakeErr> {
    UPS.fetch_add(1, Ordering::Relaxed);
    if UP_FAILS.load(Ordering::Relaxed) > 0 {
        UP_FAILS.fetch_sub(1, Ordering::Relaxed);
        return Err(FakeErr(UP_FAIL_KIND.load(Ordering::Relaxed)));
    }
    Ok(FakeDisk)
}

static DISK: LazyBlock<FakeDisk, FakeErr> = LazyBlock::new(up);
static READ_ONLY: LazyBlock<FakeDisk, FakeErr> = LazyBlock::with_policy(up, true);

fn fresh() -> super::Harness {
    let h = harness();
    DISK.reset();
    READ_ONLY.reset();
    UPS.store(0, Ordering::Relaxed);
    UP_FAILS.store(0, Ordering::Relaxed);
    UP_FAIL_KIND.store(TIMEOUT, Ordering::Relaxed);
    NEXT.store(OK, Ordering::Relaxed);
    h
}

fn ups() -> usize {
    UPS.load(Ordering::Relaxed)
}

#[test]
fn a_crc_from_the_driver_reaches_the_caller_as_bus_not_timeout() {
    let _h = fresh();
    let mut buf = [0u8; 512];
    NEXT.store(CRC, Ordering::Relaxed);
    assert_eq!(DISK.read(0, &mut buf), Err(BusError::Bus));
}

#[test]
fn a_failed_bring_up_is_classified_by_the_driver_and_retried_next_call() {
    let _h = fresh();
    let mut buf = [0u8; 512];
    UP_FAILS.store(1, Ordering::Relaxed);
    assert_eq!(DISK.read(0, &mut buf), Err(BusError::Timeout), "nothing answered");
    assert_eq!(ups(), 1);
    assert_eq!(DISK.read(0, &mut buf), Ok(()), "the next call brings it up again");
    assert_eq!(ups(), 2);

    DISK.reset();
    UP_FAILS.store(1, Ordering::Relaxed);
    UP_FAIL_KIND.store(CRC, Ordering::Relaxed);
    assert_eq!(DISK.read(0, &mut buf), Err(BusError::Bus), "a CRC during identification is not a timeout");
}

#[test]
fn an_error_drops_the_handle_so_the_next_call_starts_from_bring_up() {
    let _h = fresh();
    let mut buf = [0u8; 512];
    assert_eq!(DISK.read(0, &mut buf), Ok(()));
    assert_eq!(DISK.read(1, &mut buf), Ok(()));
    assert_eq!(ups(), 1, "a healthy handle is brought up once");
    NEXT.store(CRC, Ordering::Relaxed);
    assert_eq!(DISK.write(2, &[0; 512]), Err(BusError::Bus));
    assert_eq!(DISK.read(3, &mut buf), Ok(()));
    assert_eq!(ups(), 2, "the failure cost one fresh bring-up");
}

#[test]
fn a_read_only_device_refuses_writes_with_nack_and_still_reads() {
    let _h = fresh();
    let mut buf = [0u8; 512];
    assert_eq!(READ_ONLY.write(0, &[0; 512]), Err(BusError::Nack));
    assert_eq!(ups(), 0, "a refused write never touches the hardware");
    assert_eq!(READ_ONLY.read(0, &mut buf), Ok(()));
    assert_eq!(ups(), 1);
}

#[test]
fn capacity_comes_from_the_driver_or_is_zero() {
    let _h = fresh();
    assert_eq!(DISK.blocks(), 4096);
    DISK.reset();
    UP_FAILS.store(1, Ordering::Relaxed);
    assert_eq!(DISK.blocks(), 0, "a device that cannot come up will not state a size");
}

#[test]
fn with_reaches_the_same_driver_instance() {
    let _h = fresh();
    let mut buf = [0u8; 512];
    assert_eq!(DISK.read(0, &mut buf), Ok(()));
    assert_eq!(DISK.with(|d| Ok(d.blocks())), Ok(4096));
    assert_eq!(ups(), 1, "no second bring-up for a diagnostic");
}

#[test]
fn the_registry_refuses_a_duplicate_name() {
    let _h = fresh();
    static PROBE: dev::Device = dev::Device {
        name: "host-fake0",
        class: dev::Class::Block,
        info: "a scripted block device",
        node: None,
        block: Some(&DISK),
        flash: None,
        reserved: 0,
        status: None,
    };
    assert!(dev::register(&PROBE));
    assert!(!dev::register(&PROBE), "the same name twice is refused");
    let found = dev::by_name("host-fake0").expect("registered");
    assert_eq!(found.block.map(|b| b.blocks()), Some(4096));
}
