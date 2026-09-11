//! GPIO: runtime-configured pins with atomic set/clear via BSRR.
//!
//! Not typestate-checked, because config is a runtime call. The priority is an
//! API that stays obvious from a shell or a task. BSRR makes level changes
//! race-free without locks; mode/pull configuration is init-time only.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use thyra_hal::{InputPin, OutputPin};

use super::{exti, rcc};

const GPIO_BASE: usize = 0x5802_0000;

const MODER: usize = 0x00;
const OTYPER: usize = 0x04;
const OSPEEDR: usize = 0x08;
const PUPDR: usize = 0x0C;
const IDR: usize = 0x10;
const ODR: usize = 0x14;
const BSRR: usize = 0x18;
const AFRL: usize = 0x20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Port {
    A, B, C, D, E, F, G, H, I, J, K,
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
    port_index: u8,
}

impl Pin {
    /// Claim a pin described by a device-tree reference.
    pub fn from_ref(r: thyra_hal::dt::PinRef) -> Pin {
        const PORTS: [Port; 11] = [
            Port::A, Port::B, Port::C, Port::D, Port::E, Port::F,
            Port::G, Port::H, Port::I, Port::J, Port::K,
        ];
        Pin::new(PORTS[r.port as usize], r.pin)
    }

    /// Claim PXn and enable its port clock. No exclusivity enforcement
    /// yet: two `Pin`s on the same line are a logic bug, not UB (BSRR
    /// writes stay atomic).
    pub fn new(port: Port, n: u8) -> Pin {
        assert!(n < 16);
        let idx = port as usize;
        rcc::enable(rcc::AHB4ENR, idx as u32); // GPIOxEN bits are port-ordered
        Pin {
            base: GPIO_BASE + idx * 0x400,
            n,
            port_index: idx as u8,
        }
    }

    pub(crate) fn line(&self) -> u8 {
        self.n
    }

    pub(crate) fn port_index(&self) -> u8 {
        self.port_index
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
        Input { pin: self, exti_armed: AtomicBool::new(false) }
    }

    /// Alternate function (AF0..15), e.g. for timers/buses routed to pins.
    pub fn into_alternate(self, af: u8) {
        unsafe {
            let afr = (self.base + AFRL + 4 * (self.n as usize / 8)) as *mut u32;
            let shift = ((self.n % 8) as u32) * 4;
            write_volatile(afr, read_volatile(afr) & !(0xF << shift) | ((af as u32) << shift));
        }
        self.field2(MODER, 0b10);
    }

    /// Analog mode: hands the pad to the ADC/DAC (also the reset state
    /// of most pins).
    pub fn into_analog(self) {
        self.field2(MODER, 0b11);
    }

    /// The pad's current level via IDR; valid in any mode, including
    /// alternate function (useful for observing what a peripheral drives).
    pub fn level(&self) -> bool {
        (unsafe { read_volatile((self.base + IDR) as *const u32) }) & (1 << self.n) != 0
    }

    /// Very-high output slew (OSPEEDR 0b11). The reset default is the
    /// slowest slew, which the datasheet rates to roughly 12 MHz;
    /// mandatory for fast buses (SDMMC CK at 25 MHz, QSPI). Learned on
    /// silicon: the eMMC ran for hours on low-slew edges, then the
    /// margin evaporated and reads started desyncing mid-block.
    pub fn very_high_speed(&self) {
        self.field2(OSPEEDR, 0b11);
    }

    /// Internal pull-up, usable in any mode. Bus lines that idle
    /// released (SDMMC DAT/CMD) float without one unless the board has
    /// external resistors; the DISCO does not, per the ST BSP.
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
        let high = unsafe { read_volatile((self.pin.base + ODR) as *const u32) } & (1 << self.pin.n) != 0;
        self.set_state(!high);
    }
}

pub struct Input {
    pin: Pin,
    /// Whether [`thyra_hal::WaitEdge`] has attached the EXTI line.
    exti_armed: AtomicBool,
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

// The board-device seam: a tree reference becomes an owned pin, and a
// button can wait for its edge, here by parking on the line's EXTI
// semaphore so the core sleeps between presses.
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
        // Armed on first use for the edge asked for; a button only
        // ever asks for its press edge, so one arming serves for good.
        if !thyra_kernel::rmw::swap_bool(&self.exti_armed, true, Ordering::AcqRel) {
            let edge = if rising { exti::Edge::Rising } else { exti::Edge::Falling };
            exti::attach_semaphore(&self.pin, edge);
        }
        exti::line_semaphore(self.pin.line()).acquire();
    }
}
