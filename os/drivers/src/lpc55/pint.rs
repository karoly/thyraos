//! PINT: eight pin interrupt channels, each watching one pad for an
//! edge and waking whoever waits on it (UM11126 chapter 19).
//!
//! A channel is routed to a pad through the input multiplexer, by pad
//! number `port * 32 + pin` in `PINTSEL[channel]` (18.6.3); the pad's
//! IOCON function does not matter, only that it is not analog
//! (19.3.1). The multiplexer needs its clock while that is written and
//! may lose it again after (18.3). In edge mode (`ISEL` bit clear)
//! `IENR` and `IENF` enable the rising and falling edges, `RISE` and
//! `FALL` latch what was seen and clear on a write of one (19.6.8,
//! 19.6.9). `IST` is avoided: for an edge channel a write clears both
//! latches, but for a level channel the same write inverts the active
//! level (19.6.10), so a driver that shares the block must not touch
//! it. Channels 0 to 3 are interrupts 4 to 7, channels 4 to 7 are 32
//! to 35 (Table 8).
//!
//! Each channel has a semaphore its interrupt releases and a counter
//! it bumps, so a task can park on an edge, and a test can count them.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use thyra_kernel::sync::Semaphore;

use super::syscon;

const PINT: usize = 0x4000_4000;
const ISEL: usize = PINT + 0x00;
const SIENR: usize = PINT + 0x08;
const CIENR: usize = PINT + 0x0C;
const SIENF: usize = PINT + 0x14;
const CIENF: usize = PINT + 0x18;
const RISE: usize = PINT + 0x1C;
const FALL: usize = PINT + 0x20;

const INPUTMUX: usize = 0x4000_6000;
const PINTSEL: usize = INPUTMUX + 0xC0;

pub const CHANNELS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Rising,
    Falling,
    Both,
}

static SEMS: [Semaphore; CHANNELS] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const S: Semaphore = Semaphore::new(0);
    [S; CHANNELS]
};
static EDGES: [AtomicU32; CHANNELS] = [const { AtomicU32::new(0) }; CHANNELS];
static NEXT_FREE: AtomicU8 = AtomicU8::new(0);

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn irq_of(channel: usize) -> usize {
    if channel < 4 {
        4 + channel
    } else {
        32 + channel - 4
    }
}

macro_rules! dispatchers {
    ($($n:literal),*) => { [ $( { fn d() { fired($n) } d as fn() } ),* ] };
}
static DISPATCH: [fn(); CHANNELS] = dispatchers!(0, 1, 2, 3, 4, 5, 6, 7);

fn fired(channel: usize) {
    let bit = 1 << channel;
    set(RISE, bit);
    set(FALL, bit);
    thyra_kernel::rmw::add_u32(&EDGES[channel], 1, Ordering::Relaxed);
    SEMS[channel].release();
}

/// Hand out the next unused channel, or `None` when all eight are
/// taken. Channels are never returned: a pin that waits on an edge
/// keeps its channel for the life of the image.
pub fn claim() -> Option<usize> {
    let c = thyra_kernel::rmw::add_u8(&NEXT_FREE, 1, Ordering::Relaxed) as usize;
    (c < CHANNELS).then_some(c)
}

/// Point `channel` at the pad `port`.`pin` and arm it for `edge`.
pub fn attach(channel: usize, port: u8, pin: u8, edge: Edge) {
    syscon::enable(syscon::INPUTMUX);
    set(PINTSEL + channel * 4, port as u32 * 32 + pin as u32);
    syscon::enable(syscon::PINT);
    let bit = 1u32 << channel;
    set(ISEL, reg(ISEL) & !bit); // edge mode
    set(CIENR, bit);
    set(CIENF, bit);
    set(RISE, bit); // forget edges from before anyone listened
    set(FALL, bit);
    if edge != Edge::Falling {
        set(SIENR, bit);
    }
    if edge != Edge::Rising {
        set(SIENF, bit);
    }
    thyra_kernel::irq::register(irq_of(channel), DISPATCH[channel]);
}

/// Park until an edge that happens after this call. The semaphore
/// counts every edge, including the ones nobody was waiting for, so a
/// plain acquire would return at once on a stale count; this consumes
/// those until the edge counter has moved.
pub fn wait(channel: usize) {
    let seen = EDGES[channel].load(Ordering::Acquire);
    loop {
        SEMS[channel].acquire();
        if EDGES[channel].load(Ordering::Acquire) != seen {
            return;
        }
    }
}

/// Edges the channel has seen since it was attached.
pub fn edges(channel: usize) -> u32 {
    EDGES[channel].load(Ordering::Relaxed)
}
