//! GPIO: runtime-configured pins with atomic set/clear via BSRR.
//!
//! The register block is the one every modern STM32 carries
//! (MODER/OTYPER/OSPEEDR/PUPDR/IDR/ODR/BSRR/AFR), so this is the H7
//! driver's shape with two differences that matter: the ports live on
//! the L0's dedicated IOPORT bus at 0x5000_0000, and their clocks are
//! in `RCC_IOPENR` rather than an AHB enable register. Both come from
//! ST's CMSIS device header for the part.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{InputPin, OutputPin};

use super::rcc;

const GPIO_BASE: usize = 0x5000_0000;

const MODER: usize = 0x00;
const OTYPER: usize = 0x04;
const OSPEEDR: usize = 0x08;
const PUPDR: usize = 0x0C;
const IDR: usize = 0x10;
const ODR: usize = 0x14;
const BSRR: usize = 0x18;
const AFRL: usize = 0x20;

/// The ports this part brings out. The STM32L053 bonds A, B, C, D and
/// H; the block for each exists whether or not the package has the
/// pins, and the tree decides which are real.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Port {
    A,
    B,
    C,
    D,
    E,
    H,
}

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
    /// Claim a pin described by a device-tree reference.
    pub fn from_ref(r: thyra_hal::dt::PinRef) -> Pin {
        const PORTS: [Port; 6] = [Port::A, Port::B, Port::C, Port::D, Port::E, Port::H];
        Pin::new(PORTS[r.port as usize], r.pin)
    }

    /// Claim PXn and enable its port clock. No exclusivity enforcement:
    /// two `Pin`s on one line are a logic bug, not UB, since BSRR
    /// writes stay atomic.
    pub fn new(port: Port, n: u8) -> Pin {
        assert!(n < 16);
        // Port H is the odd one: its block sits where G would be, at
        // index 7 of the IOPORT bus, and its enable bit follows.
        let idx = match port {
            Port::H => 7,
            other => other as usize,
        };
        rcc::enable(rcc::IOPENR, rcc::iop_bit(idx as u8));
        Pin { base: GPIO_BASE + idx * 0x400, n }
    }

    fn field2(&self, reg: usize, value: u32) {
        unsafe {
            let addr = (self.base + reg) as *mut u32;
            let shift = (self.n as u32) * 2;
            write_volatile(addr, read_volatile(addr) & !(0b11 << shift) | (value << shift));
        }
    }

    pub fn into_output(self) -> Output {
        self.field2(MODER, 0b01);
        Output { pin: self }
    }

    pub fn into_input(self, pull: Pull) -> Input {
        self.field2(
            PUPDR,
            match pull {
                Pull::None => 0b00,
                Pull::Up => 0b01,
                Pull::Down => 0b10,
            },
        );
        self.field2(MODER, 0b00);
        Input { pin: self }
    }

    /// Alternate function (AF0..7 on this part), for a pad a peripheral
    /// drives.
    pub fn into_alternate(self, af: u8) {
        unsafe {
            let afr = (self.base + AFRL + 4 * (self.n as usize / 8)) as *mut u32;
            let shift = ((self.n % 8) as u32) * 4;
            write_volatile(afr, read_volatile(afr) & !(0xF << shift) | ((af as u32) << shift));
        }
        self.field2(MODER, 0b10);
    }

    /// Analog mode, which is also the reset state of most pads.
    pub fn into_analog(self) {
        self.field2(MODER, 0b11);
    }

    /// The pad's current level via IDR; valid in any mode, including
    /// alternate function.
    pub fn level(&self) -> bool {
        (unsafe { read_volatile((self.base + IDR) as *const u32) }) & (1 << self.n) != 0
    }

    /// Highest output slew (OSPEEDR 0b11). The reset default is the
    /// slowest, which is right for an LED and not for a bus.
    pub fn very_high_speed(&self) {
        self.field2(OSPEEDR, 0b11);
    }

    pub fn pull_up(&self) {
        self.field2(PUPDR, 0b01);
    }

    /// Open-drain (defaults to push-pull).
    pub fn open_drain(&self) {
        unsafe {
            let addr = (self.base + OTYPER) as *mut u32;
            write_volatile(addr, read_volatile(addr) | (1 << self.n));
        }
    }
}

pub struct Output {
    pin: Pin,
}

impl Output {
    pub fn pin(&self) -> &Pin {
        &self.pin
    }
}

impl OutputPin for Output {
    fn set_high(&mut self) {
        unsafe { write_volatile((self.pin.base + BSRR) as *mut u32, 1 << self.pin.n) }
    }
    fn set_low(&mut self) {
        unsafe { write_volatile((self.pin.base + BSRR) as *mut u32, 1 << (self.pin.n + 16)) }
    }
    fn toggle(&mut self) {
        let high =
            unsafe { read_volatile((self.pin.base + ODR) as *const u32) } & (1 << self.pin.n) != 0;
        self.set_state(!high);
    }
}

pub struct Input {
    pin: Pin,
}

impl Input {
    pub fn pin(&self) -> &Pin {
        &self.pin
    }
}

impl InputPin for Input {
    fn is_high(&self) -> bool {
        (unsafe { read_volatile((self.pin.base + IDR) as *const u32) }) & (1 << self.pin.n) != 0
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

// No `WaitEdge`: EXTI on this part is a different block from the H7's
// and nothing here needs an edge yet. A button reads its level.
