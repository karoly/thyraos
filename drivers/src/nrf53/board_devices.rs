//! Behavioral device types constructed from device-tree nodes, the
//! nRF53 flavor of the board contract (`take_led`/`take_button`).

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

/// A button read by polling; no wakeup wiring yet (GPIOTE later).
pub struct Button {
    input: Input,
    active_high: bool,
}

impl Button {
    pub fn bind(node: ButtonNode) -> Button {
        // The board's buttons float without their pull-up.
        let pull = if node.active_high { Pull::Down } else { Pull::Up };
        Button {
            input: Pin::from_ref(node.pin).into_input(pull),
            active_high: node.active_high,
        }
    }

    pub fn is_pressed(&self) -> bool {
        self.input.is_high() == self.active_high
    }
}
