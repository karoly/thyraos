//! XMC4 GPIO: per-pin byte-wide IOCR config, atomic set/reset via OMR.
//!
//! IOCR PC encoding (5 bits << 3 within the pin's byte): 0x00 input
//! tristate, 0x02 input pull-up, 0x10 GP push-pull output, 0x11..0x14
//! ALT1..ALT4 push-pull.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{InputPin, OutputPin};

const PORT_BASE: usize = 0x4802_8000;
const PORT_STRIDE: usize = 0x100;

const OMR: usize = 0x04;
const IOCR0: usize = 0x10;
const IN: usize = 0x24;
/// Pin Function Decision Control: read-only on ports 0..13, writable on
/// the analog ports 14/15, where a set bit means "digital input disabled".
const PDISC: usize = 0x60;
const FIRST_ANALOG_PORT: u8 = 14;

pub struct Pin {
    base: usize,
    n: u8,
    port: u8,
}

#[derive(Clone, Copy)]
pub enum Mode {
    InputTristate,
    InputPullUp,
    Output,
    Alt(u8), // 1..=4
}

impl Pin {
    pub fn from_ref(r: thyra_hal::dt::PinRef) -> Pin {
        Pin {
            base: PORT_BASE + r.port as usize * PORT_STRIDE,
            n: r.pin,
            port: r.port,
        }
    }

    /// Ports 14/15 are analog: their pins power up with the digital input
    /// stage disabled, so a button on P15.x reads as a constant level
    /// until its PDISC bit is cleared.
    fn enable_digital(&self) {
        if self.port >= FIRST_ANALOG_PORT {
            unsafe {
                let reg = (self.base + PDISC) as *mut u32;
                write_volatile(reg, read_volatile(reg) & !(1 << self.n));
            }
        }
    }

    /// Hand the pin to a peripheral's hardware control (HWSEL = HW0,
    /// the pin's *first* hardware controller): how SDMMC owns its
    /// pins and how the ETH MAC owns the bidirectional MDIO line;
    /// direction and function switch with the controller's state
    /// machine, no ALT function involved. (Trap found on silicon:
    /// P2.0's ETH0.MDO slot is HW0, not HW1; under HW1 the pin never
    /// drives and every PHY read floats to 0xFFFF.)
    pub fn hardware_control(&self) {
        self.set_mode(Mode::InputTristate);
        self.enable_digital();
        unsafe {
            let r = (self.base + 0x74) as *mut u32; // HWSEL
            let shift = (self.n as u32) * 2;
            write_volatile(r, read_volatile(r) & !(0b11 << shift) | (0b01 << shift));
        }
    }

    /// Pad driver mode (PDR, 3-bit field per pin): 0 strong-sharp,
    /// 1 strong-medium, 2 strong-soft (reset), 4 medium, 7 weak. The
    /// 50 MHz RMII outputs need the strong classes.
    pub fn output_strength(&self, pdr: u8) {
        unsafe {
            let r = (self.base + 0x40 + 4 * (self.n as usize / 8)) as *mut u32;
            let shift = 4 * (self.n as u32 % 8);
            write_volatile(r, read_volatile(r) & !(0b111 << shift) | ((pdr as u32) << shift));
        }
    }

    pub fn set_mode(&self, mode: Mode) {
        let pc: u32 = match mode {
            Mode::InputTristate => 0x00,
            Mode::InputPullUp => 0x02,
            Mode::Output => 0x10,
            Mode::Alt(n) => 0x10 + n as u32,
        };
        unsafe {
            let reg = (self.base + IOCR0 + 4 * (self.n as usize / 4)) as *mut u32;
            let shift = 8 * (self.n as u32 % 4) + 3; // PC field starts at bit 3
            let v = read_volatile(reg) & !(0x1F << shift) | (pc << shift);
            write_volatile(reg, v);
        }
    }

    /// The level at the pad, whoever is driving it.
    ///
    /// `Pn_IN` follows the pad rather than the output register, so this
    /// reads a pin that a peripheral owns just as well as one the CPU
    /// does: it is how a PWM can be checked against its own output
    /// without a scope.
    pub fn level(&self) -> bool {
        (unsafe { read_volatile((self.base + IN) as *const u32) }) & (1 << self.n) != 0
    }

    pub fn into_output(self) -> Output {
        self.enable_digital();
        self.set_mode(Mode::Output);
        Output { pin: self }
    }

    pub fn into_input(self, pull_up: bool) -> Input {
        self.enable_digital();
        self.set_mode(if pull_up { Mode::InputPullUp } else { Mode::InputTristate });
        Input { pin: self }
    }
}

pub struct Output {
    pin: Pin,
}

impl OutputPin for Output {
    fn set_high(&mut self) {
        unsafe { write_volatile((self.pin.base + OMR) as *mut u32, 1 << self.pin.n) }
    }
    fn set_low(&mut self) {
        unsafe { write_volatile((self.pin.base + OMR) as *mut u32, 1 << (self.pin.n + 16)) }
    }
    fn toggle(&mut self) {
        // OMR with both set+reset bits = toggle (hardware-defined).
        unsafe {
            write_volatile(
                (self.pin.base + OMR) as *mut u32,
                (1 << self.pin.n) | (1 << (self.pin.n + 16)),
            )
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
// button can wait for its edge. The ERU cannot see this board's
// buttons (P15 has no ERU input; see `eru.rs`), so waiting polls.
impl thyra_hal::OutputFromPin for Output {
    fn output_from(pin: thyra_hal::dt::PinRef) -> Output {
        Pin::from_ref(pin).into_output()
    }
}

impl thyra_hal::InputFromPin for Input {
    fn input_from(pin: thyra_hal::dt::PinRef, pull: thyra_hal::Pull) -> Input {
        // This port has pull-up or tristate; a pull-down request gets
        // the tristate, which the tree's own resistor then settles.
        Pin::from_ref(pin).into_input(pull == thyra_hal::Pull::Up)
    }
}

impl thyra_hal::WaitEdge for Input {
    fn wait_edge(&self, rising: bool) {
        crate::poll_edge(self, rising);
    }
}
