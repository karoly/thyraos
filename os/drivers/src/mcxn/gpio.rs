//! GPIO: one block per port, 0x2000 apart from 0x4009_6000 (the
//! header's `GPIOn_BASE_NS` lines). The Kinetis register set:
//! direction in `PDDR` at +0x54, the pad reads back through `PDIR` at
//! +0x50, and writes go to `PSOR`/`PCOR`/`PTOR` at +0x44/+0x48/+0x4C,
//! so an output never read-modify-writes. The pin's mux and pull live
//! in PORT, which this programs on the way in.
//!
//! A button's edge wait parks on the port interrupt ([`super::gpioirq`])
//! so the core sleeps between presses; with all eight slots taken the
//! pad polls, which is the same answer a little later.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU8, Ordering};

use thyra_hal::{InputPin, OutputPin};

use super::{gpioirq, port, syscon};

const GPIO0: usize = 0x4009_6000;
const PSOR: usize = 0x44;
const PCOR: usize = 0x48;
const PTOR: usize = 0x4C;
const PDIR: usize = 0x50;
const PDDR: usize = 0x54;

pub use port::Pull;

pub struct Pin {
    port: u8,
    n: u8,
}

impl Pin {
    /// Claim a pin from a device-tree reference (`P<port>.<pin>`).
    pub fn from_ref(r: thyra_hal::dt::PinRef) -> Pin {
        Pin::new(r.port, r.pin)
    }

    pub fn new(port: u8, n: u8) -> Pin {
        assert!(port < 5 && n < 32);
        syscon::enable(match port {
            0 => syscon::GPIO0,
            1 => syscon::GPIO1,
            _ => panic!("gpio {port}: clock gate not wired"),
        });
        Pin { port, n }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (GPIO0 + self.port as usize * 0x2000 + off) as *mut u32
    }

    /// `(port, pin)`, for blocks that name pads by number.
    pub fn id(&self) -> (u8, u8) {
        (self.port, self.n)
    }

    /// The pad's level, whoever drives it.
    pub fn level(&self) -> bool {
        (unsafe { read_volatile(self.reg(PDIR)) }) & (1 << self.n) != 0
    }

    pub fn into_output(self) -> Output {
        port::gpio(self.port, self.n, Pull::None);
        unsafe {
            let dir = read_volatile(self.reg(PDDR));
            write_volatile(self.reg(PDDR), dir | 1 << self.n);
        }
        Output { pin: self }
    }

    pub fn into_input(self, pull: Pull) -> Input {
        port::gpio(self.port, self.n, pull);
        unsafe {
            let dir = read_volatile(self.reg(PDDR));
            write_volatile(self.reg(PDDR), dir & !(1 << self.n));
        }
        Input { pin: self, slot: AtomicU8::new(0) }
    }
}

pub struct Output {
    pin: Pin,
}

impl OutputPin for Output {
    fn set_high(&mut self) {
        unsafe { write_volatile(self.pin.reg(PSOR), 1 << self.pin.n) }
    }
    fn set_low(&mut self) {
        unsafe { write_volatile(self.pin.reg(PCOR), 1 << self.pin.n) }
    }
    fn toggle(&mut self) {
        unsafe { write_volatile(self.pin.reg(PTOR), 1 << self.pin.n) }
    }
}

pub struct Input {
    pin: Pin,
    /// The interrupt slot plus one once [`thyra_hal::WaitEdge`] has
    /// claimed one for this pad; zero until then.
    slot: AtomicU8,
}

impl InputPin for Input {
    fn is_high(&self) -> bool {
        self.pin.level()
    }
}

// The board-device seam: a tree reference becomes an owned pin.
impl thyra_hal::OutputFromPin for Output {
    fn output_from(pin: thyra_hal::dt::PinRef) -> Output {
        Pin::from_ref(pin).into_output()
    }
}

impl thyra_hal::InputFromPin for Input {
    fn input_from(pin: thyra_hal::dt::PinRef, pull: thyra_hal::Pull) -> Input {
        let pull = match pull {
            thyra_hal::Pull::None => Pull::None,
            thyra_hal::Pull::Up => Pull::Up,
            thyra_hal::Pull::Down => Pull::Down,
        };
        Pin::from_ref(pin).into_input(pull)
    }
}

impl thyra_hal::WaitEdge for Input {
    fn wait_edge(&self, rising: bool) {
        let mut slot = self.slot.load(Ordering::Acquire);
        if slot == 0 {
            match gpioirq::claim() {
                Some(c) => {
                    let (port, n) = self.pin.id();
                    let edge = if rising { gpioirq::Edge::Rising } else { gpioirq::Edge::Falling };
                    gpioirq::attach(c, port, n, edge);
                    self.slot.store(c as u8 + 1, Ordering::Release);
                    slot = c as u8 + 1;
                }
                None => return crate::poll_edge(self, rising),
            }
        }
        gpioirq::wait(slot as usize - 1);
    }
}
