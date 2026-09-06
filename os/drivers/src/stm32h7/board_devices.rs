//! Behavioral device types constructed from device-tree nodes: what a
//! board hands out from its `take_*` singletons.

use thyra_hal::dt::ButtonNode;
use thyra_hal::InputPin;

use super::exti::{self, Edge};
use super::gpio::{Input, Output, Pin, Pull};

impl thyra_hal::OutputFromPin for Output {
    fn output_from(pin: thyra_hal::dt::PinRef) -> Output {
        Pin::from_ref(pin).into_output()
    }
}

/// The board's LED: the generic [`thyra_hal::Led`] over this vendor's
/// output pin (on/off honor the tree's `active_high`).
pub type Led = thyra_hal::Led<Output>;

/// A button whose press edge wakes waiting tasks. EXTI, NVIC and the
/// semaphore are wired inside `bind`; consumers just [`Button::wait_press`].
pub struct Button {
    input: Input,
    line: u8,
    active_high: bool,
}

impl Button {
    pub fn bind(node: ButtonNode) -> Button {
        let input = Pin::from_ref(node.pin).into_input(Pull::None);
        let edge = if node.active_high { Edge::Rising } else { Edge::Falling };
        exti::attach_semaphore(input.pin(), edge);
        Button {
            line: input.pin().line(),
            input,
            active_high: node.active_high,
        }
    }

    /// Block the calling task until the next press.
    pub fn wait_press(&self) {
        exti::line_semaphore(self.line).acquire();
    }

    pub fn is_pressed(&self) -> bool {
        self.input.is_high() == self.active_high
    }
}
