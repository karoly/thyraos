//! Behavioral devices for XMC boards (same shapes as the stm32h7 ones).
//! `Button::wait_press` polls at tick rate for now; the ERU (event
//! request unit, XMC's EXTI equivalent) upgrade comes with the driver
//! wave.

use thyra_hal::dt::ButtonNode;
use thyra_hal::InputPin;

use super::gpio::{Input, Output, Pin};

impl thyra_hal::OutputFromPin for Output {
    fn output_from(pin: thyra_hal::dt::PinRef) -> Output {
        Pin::from_ref(pin).into_output()
    }
}

/// The board's LED: the generic [`thyra_hal::Led`] over this vendor's
/// output pin (on/off honor the tree's `active_high`).
pub type Led = thyra_hal::Led<Output>;

pub struct Button {
    input: Input,
    active_high: bool,
}

impl Button {
    pub fn bind(node: ButtonNode) -> Button {
        Button {
            input: Pin::from_ref(node.pin).into_input(!node.active_high),
            active_high: node.active_high,
        }
    }
    pub fn is_pressed(&self) -> bool {
        self.input.is_high() == self.active_high
    }
    /// Poll for a press edge at tick rate (ERU-interrupt upgrade later).
    pub fn wait_press(&self) {
        while self.is_pressed() {
            thyra_kernel::sched::sleep(1);
        }
        while !self.is_pressed() {
            thyra_kernel::sched::sleep(1);
        }
    }
}
