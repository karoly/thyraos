//! Behavioral device types constructed from device-tree nodes, the
//! LPC55 flavor of the board contract (`take_led`/`take_button`).

use thyra_hal::dt::ButtonNode;
use thyra_hal::InputPin;

use super::gpio::{Input, Output, Pin, Pull};

impl thyra_hal::OutputFromPin for Output {
    fn output_from(pin: thyra_hal::dt::PinRef) -> Output {
        Pin::from_ref(pin).into_output()
    }
}

/// The board's LED: the generic [`thyra_hal::Led`] over this vendor's
/// output pin (on/off honor the tree's `active_high`).
pub type Led = thyra_hal::Led<Output>;

/// A button read by polling; PINT wakeups come later.
pub struct Button {
    input: Input,
    active_high: bool,
}

impl Button {
    pub fn bind(node: ButtonNode) -> Button {
        let pull = if node.active_high { Pull::Down } else { Pull::Up };
        Button {
            input: Pin::from_ref(node.pin).into_input(pull),
            active_high: node.active_high,
        }
    }

    pub fn is_pressed(&self) -> bool {
        self.input.is_high() == self.active_high
    }

    /// Poll for a press edge at tick rate.
    pub fn wait_press(&self) {
        while self.is_pressed() {
            thyra_kernel::sched::sleep(1);
        }
        while !self.is_pressed() {
            thyra_kernel::sched::sleep(1);
        }
    }
}
