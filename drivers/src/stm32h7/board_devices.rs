//! Behavioral device types constructed from device-tree nodes: what a
//! board hands out from its `take_*` singletons.

use thyra_hal::dt::{ButtonNode, LedNode};
use thyra_hal::{InputPin, OutputPin};

use super::exti::{self, Edge};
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

/// A button whose press edge wakes waiting tasks — EXTI, NVIC and the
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
