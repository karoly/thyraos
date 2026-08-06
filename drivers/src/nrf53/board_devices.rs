//! Behavioral device types constructed from device-tree nodes, the
//! nRF53 flavor of the board contract (`take_led`/`take_button`).

use thyra_hal::dt::{ButtonNode, LedNode};
use thyra_hal::{InputPin, OutputPin};

use super::gpio::{Input, Output, Pin, Pull};

/// An LED that knows its own polarity.
pub struct Led {
    out: Output,
    active_high: bool,
}

impl Led {
    pub fn bind(node: LedNode) -> Led {
        let mut led = Led {
            out: Pin::from_ref(node.pin).into_output(),
            active_high: node.active_high,
        };
        led.off();
        led
    }

    pub fn on(&mut self) {
        self.out.set_state(self.active_high);
    }

    pub fn off(&mut self) {
        self.out.set_state(!self.active_high);
    }

    pub fn toggle(&mut self) {
        self.out.toggle();
    }
}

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
