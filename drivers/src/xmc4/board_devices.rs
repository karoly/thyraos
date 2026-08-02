//! Behavioral devices for XMC boards (same shapes as the stm32h7 ones).
//! `Button::wait_press` polls at tick rate for now — the ERU (event
//! request unit, XMC's EXTI equivalent) upgrade comes with the driver
//! wave.

use thyra_hal::dt::{ButtonNode, LedNode};
use thyra_hal::{InputPin, OutputPin};

use super::gpio::{Input, Output, Pin};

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
