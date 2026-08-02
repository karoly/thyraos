//! LED and button shapes for RTD16xx boards, matching the stm32h7 and
//! xmc4 ones.
//!
//! `Button::wait_press` polls at tick rate; the ISO GPIO interrupt lines
//! reach the GIC through Realtek's IRQ mux, which has no driver yet.

use thyra_hal::dt::{ButtonNode, LedNode, PinRef};

use super::gpio::Gpio;

/// ISO GPIO base, set once by the platform before any pin is bound.
static mut BASE: usize = 0;

/// Point the pin dialect at this board's ISO GPIO block.
///
/// # Safety
/// Call once during platform init, before binding any LED or button.
pub unsafe fn init(base: usize) {
    BASE = base;
}

fn gpio() -> Gpio {
    // SAFETY: `init` supplied the block; every later access is a read.
    unsafe { Gpio::new(BASE) }
}

/// Flat GPIO number for the RTD16xx dialect: `gpio(62)` is GPIO 62. The
/// controller has a single 82-pin space, so `PinRef::port` is unused.
pub const fn gpio_pin(n: u8) -> PinRef {
    PinRef::new(0, n)
}

pub struct Led {
    pin: u32,
    active_high: bool,
}

impl Led {
    pub fn bind(node: LedNode) -> Led {
        let led = Led { pin: node.pin.pin as u32, active_high: node.active_high };
        // Drive to "off" as the pin becomes an output.
        gpio().set_output(led.pin, !led.active_high);
        led
    }

    pub fn on(&mut self) {
        gpio().write(self.pin, self.active_high);
    }

    pub fn off(&mut self) {
        gpio().write(self.pin, !self.active_high);
    }

    pub fn toggle(&mut self) {
        gpio().toggle(self.pin);
    }
}

pub struct Button {
    pin: u32,
    active_high: bool,
}

impl Button {
    pub fn bind(node: ButtonNode) -> Button {
        let b = Button { pin: node.pin.pin as u32, active_high: node.active_high };
        gpio().set_input(b.pin);
        b
    }

    pub fn is_pressed(&self) -> bool {
        gpio().read(self.pin) == self.active_high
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
