//! GPIO port interrupts: any pin can raise its port's interrupt on an
//! edge, and wake whoever waits on it.
//!
//! The Kinetis scheme, per `GPIO_Type` in the header: `ICR[pin]`
//! (+0x80) holds the pin's interrupt configuration in `IRQC` (bits
//! 19:16; 0x9 rising, 0xA falling, 0xB either edge, NXP's
//! `kGPIO_Interrupt*` codes), `IRQS` (bit 20) picks which of the
//! port's two interrupt outputs it raises, and `ISF` (bit 24) latches
//! the event, cleared by writing one to it or to the pin's bit in
//! `ISFR[0]` (+0x120). Output 0 of port `n` is NVIC line `17 + 2n`
//! (`GPIO00_IRQn` 17, `GPIO10_IRQn` 19, ... header); only output 0 is
//! used here. There is a separate PINT block on this part too, with
//! eight channels and a pattern engine; the port interrupt covers
//! every pin at no routing cost, which is what a button wants.
//!
//! Each of eight slots has a semaphore its interrupt releases and a
//! counter it bumps, so a task can park on an edge and a test can
//! count them.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use thyra_kernel::sync::Semaphore;

use super::syscon;

const GPIO0: usize = 0x4009_6000;
const ICR: usize = 0x80;
const ISFR0: usize = 0x120;
const ICR_IRQC_SHIFT: u32 = 16;
const ICR_ISF: u32 = 1 << 24;

pub const SLOTS: usize = 8;
const PORTS: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Rising,
    Falling,
    Both,
}

static SEMS: [Semaphore; SLOTS] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const S: Semaphore = Semaphore::new(0);
    [S; SLOTS]
};
static EDGES: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];
/// `port * 32 + pin + 1` of each slot's pad; zero while unclaimed.
static PADS: [AtomicU8; SLOTS] = [const { AtomicU8::new(0) }; SLOTS];
static NEXT_FREE: AtomicU8 = AtomicU8::new(0);

fn base(port: usize) -> usize {
    GPIO0 + port * 0x2000
}

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

const fn irq_of(port: usize) -> usize {
    17 + 2 * port
}

macro_rules! dispatchers {
    ($($n:literal),*) => { [ $( { fn d() { fired($n) } d as fn() } ),* ] };
}
static DISPATCH: [fn(); PORTS] = dispatchers!(0, 1, 2, 3, 4);

fn fired(port: usize) {
    let flags = reg(base(port) + ISFR0);
    set(base(port) + ISFR0, flags);
    let mut left = flags;
    while left != 0 {
        let pin = left.trailing_zeros() as usize;
        left &= left - 1;
        let pad = (port * 32 + pin + 1) as u8;
        for slot in 0..SLOTS {
            if PADS[slot].load(Ordering::Relaxed) == pad {
                thyra_kernel::rmw::add_u32(&EDGES[slot], 1, Ordering::Relaxed);
                SEMS[slot].release();
            }
        }
    }
}

/// Hand out the next unused slot, or `None` when all eight are taken.
/// Slots are never returned: a pin that waits on an edge keeps its
/// slot for the life of the image.
pub fn claim() -> Option<usize> {
    let c = thyra_kernel::rmw::add_u8(&NEXT_FREE, 1, Ordering::Relaxed) as usize;
    (c < SLOTS).then_some(c)
}

/// Route `slot` to pad `port`/`pin` for `edge`, and install the port's
/// interrupt. The pad's mux is whoever owns the pin's business; an
/// input buffer (`PCR.IBE`) it must have.
pub fn attach(slot: usize, port: u8, pin: u8, edge: Edge) {
    let (port, pin) = (port as usize, pin as usize);
    syscon::enable(match port {
        0 => syscon::GPIO0,
        1 => syscon::GPIO1,
        _ => panic!("gpio {port}: clock gate not wired"),
    });
    PADS[slot].store((port * 32 + pin + 1) as u8, Ordering::Release);
    let irqc = match edge {
        Edge::Rising => 0x9,
        Edge::Falling => 0xA,
        Edge::Both => 0xB,
    };
    // Forget edges from before anyone listened, then arm.
    set(base(port) + ICR + pin * 4, ICR_ISF);
    set(base(port) + ICR + pin * 4, irqc << ICR_IRQC_SHIFT);
    thyra_kernel::irq::register(irq_of(port), DISPATCH[port]);
}

/// Park until the next edge on `slot`'s pad.
pub fn wait(slot: usize) {
    let seen = EDGES[slot].load(Ordering::Acquire);
    loop {
        SEMS[slot].acquire();
        if EDGES[slot].load(Ordering::Acquire) != seen {
            return;
        }
    }
}

/// Edges seen on `slot` since it was attached.
pub fn edges(slot: usize) -> u32 {
    EDGES[slot].load(Ordering::Relaxed)
}
