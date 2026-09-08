//! GPIO: two 32-line ports behind one block. Direction is `DIR[port]`
//! at +0x2000, the pad reads back through `PIN[port]` at +0x2100, and
//! writes go to the `SET`/`CLR`/`NOT` words at +0x2200/+0x2280/+0x2300,
//! so an output never read-modify-writes. Offsets per `GPIO_Type` in
//! NXP's header. The pin's mux and pull live in IOCON, which this
//! programs on the way in.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU8, Ordering};

use thyra_hal::{InputPin, OutputPin};

use super::{iocon, pint, syscon};

const GPIO: usize = 0x4008_C000;
const DIR: usize = 0x2000;
const PIN: usize = 0x2100;
const SET: usize = 0x2200;
const CLR: usize = 0x2280;
const NOT: usize = 0x2300;

pub use iocon::Pull;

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
        assert!(port < 2 && n < 32);
        syscon::enable(if port == 0 { syscon::GPIO0 } else { syscon::GPIO1 });
        Pin { port, n }
    }

    fn reg(&self, off: usize) -> *mut u32 {
        (GPIO + off + self.port as usize * 4) as *mut u32
    }

    /// `(port, pin)`, for blocks that name pads by number.
    pub fn id(&self) -> (u8, u8) {
        (self.port, self.n)
    }

    /// The pad's level, whoever drives it.
    pub fn level(&self) -> bool {
        (unsafe { read_volatile(self.reg(PIN)) }) & (1 << self.n) != 0
    }

    pub fn into_output(self) -> Output {
        iocon::gpio(self.port, self.n, Pull::None);
        unsafe {
            let dir = read_volatile(self.reg(DIR));
            write_volatile(self.reg(DIR), dir | 1 << self.n);
        }
        Output { pin: self }
    }

    pub fn into_input(self, pull: Pull) -> Input {
        iocon::gpio(self.port, self.n, pull);
        unsafe {
            let dir = read_volatile(self.reg(DIR));
            write_volatile(self.reg(DIR), dir & !(1 << self.n));
        }
        Input { pin: self, pint: AtomicU8::new(0) }
    }
}

pub struct Output {
    pin: Pin,
}

impl OutputPin for Output {
    fn set_high(&mut self) {
        unsafe { write_volatile(self.pin.reg(SET), 1 << self.pin.n) }
    }
    fn set_low(&mut self) {
        unsafe { write_volatile(self.pin.reg(CLR), 1 << self.pin.n) }
    }
    fn toggle(&mut self) {
        unsafe { write_volatile(self.pin.reg(NOT), 1 << self.pin.n) }
    }
}

pub struct Input {
    pin: Pin,
    /// The PINT channel plus one once [`thyra_hal::WaitEdge`] has
    /// claimed one for this pad; zero until then.
    pint: AtomicU8,
}

impl InputPin for Input {
    fn is_high(&self) -> bool {
        self.pin.level()
    }
}

// The board-device seam: a tree reference becomes an owned pin, and a
// button can wait for its edge, parked on a PINT channel's semaphore
// so the core sleeps between presses.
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
        // A channel on first use, for the edge asked for; a button only
        // ever asks for its press edge. With all eight channels taken
        // this pad polls, which is the same answer a little later.
        let mut ch = self.pint.load(Ordering::Acquire);
        if ch == 0 {
            match pint::claim() {
                Some(c) => {
                    let (port, n) = self.pin.id();
                    let edge = if rising { pint::Edge::Rising } else { pint::Edge::Falling };
                    pint::attach(c, port, n, edge);
                    self.pint.store(c as u8 + 1, Ordering::Release);
                    ch = c as u8 + 1;
                }
                None => return crate::poll_edge(self, rising),
            }
        }
        pint::wait(ch as usize - 1);
    }
}
