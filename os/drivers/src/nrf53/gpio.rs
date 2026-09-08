//! GPIO for the nRF5340 application core (secure addresses; this
//! kernel runs Secure with the SPU at reset defaults). Two ports:
//! P0 with 32 lines, P1 with 16. Registers per the product SVD:
//! OUT/OUTSET/OUTCLR at +0x004.., IN +0x010, DIR +0x014, per-pin
//! config at +0x200 + 4n.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{InputPin, OutputPin};

const P0: usize = 0x5084_2500;
const P1: usize = 0x5084_2800;

const OUTSET: usize = 0x008;
const OUTCLR: usize = 0x00C;
const IN: usize = 0x010;
const PIN_CNF: usize = 0x200;

// PIN_CNF fields: DIR (bit 0), INPUT buffer disconnect (bit 1),
// PULL (bits 2..3: 1 = down, 3 = up).
const CNF_OUTPUT: u32 = 0b11; // driven, input buffer disconnected
const CNF_INPUT: u32 = 0b00;

#[derive(Clone, Copy)]
pub enum Pull {
    None,
    Up,
    Down,
}

pub struct Pin {
    base: usize,
    n: u8,
}

impl Pin {
    /// Claim a pin from a device-tree reference: port 0 is P0, port 1
    /// is P1.
    pub fn from_ref(r: thyra_hal::dt::PinRef) -> Pin {
        Pin::new(r.port, r.pin)
    }

    pub fn new(port: u8, n: u8) -> Pin {
        assert!(port < 2 && n < 32);
        Pin { base: if port == 0 { P0 } else { P1 }, n }
    }

    fn cnf(&self, v: u32) {
        unsafe {
            write_volatile((self.base + PIN_CNF + 4 * self.n as usize) as *mut u32, v);
        }
    }

    pub fn into_output(self) -> Output {
        self.cnf(CNF_OUTPUT);
        Output { pin: self }
    }

    pub fn into_input(self, pull: Pull) -> Input {
        self.cnf(
            CNF_INPUT
                | match pull {
                    Pull::None => 0,
                    Pull::Down => 0b01 << 2,
                    Pull::Up => 0b11 << 2,
                },
        );
        Input { pin: self }
    }
}

pub struct Output {
    pin: Pin,
}

impl OutputPin for Output {
    fn set_high(&mut self) {
        unsafe { write_volatile((self.pin.base + OUTSET) as *mut u32, 1 << self.pin.n) }
    }
    fn set_low(&mut self) {
        unsafe { write_volatile((self.pin.base + OUTCLR) as *mut u32, 1 << self.pin.n) }
    }
    fn toggle(&mut self) {
        let out = unsafe { read_volatile((self.pin.base + 0x004) as *const u32) };
        if out & (1 << self.pin.n) != 0 {
            self.set_low()
        } else {
            self.set_high()
        }
    }
}

pub struct Input {
    pin: Pin,
}

impl InputPin for Input {
    fn is_high(&self) -> bool {
        (unsafe { read_volatile((self.pin.base + IN) as *const u32) }) & (1 << self.pin.n) != 0
    }
}

// The board-device seam: a tree reference becomes an owned pin, and a
// button can wait for its edge. GPIOTE has no driver yet, so waiting
// polls.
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
        crate::poll_edge(self, rising);
    }
}
