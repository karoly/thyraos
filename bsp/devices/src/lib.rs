//! The things a board has and the OS does not: LEDs and buttons.
//!
//! An operating system knows pins. Which pin has an LED soldered to it,
//! which way round the LED is wired, and that a pressed button reads
//! low on this board and high on that one, are facts about a board,
//! so the types that carry them live under `bsp/`, not `os/`.
//!
//! The seam to the OS is two small traits in `thyra_hal`:
//! [`OutputFromPin`] and [`InputFromPin`] turn a tree's [`PinRef`] into
//! a vendor's owned pin, and [`WaitEdge`] lets a button block on a
//! press however the vendor wakes it. Everything in here is generic
//! over those, so a new chip adds three `impl`s to its GPIO driver and
//! gets every board device for free; a new board adds a `leds` node
//! to its tree and no Rust at all.
//!
//! The tree compiler generates, per board, `Led` and `Button` aliases
//! over the family's pin types and the `take_led(i)`/`take_button(i)`
//! singletons that bind them.

#![no_std]

use core::sync::atomic::{AtomicU8, Ordering};

use thyra_hal::dt::PinRef;
use thyra_hal::{InputFromPin, InputPin, OutputFromPin, OutputPin, Pull, WaitEdge};
use thyra_kernel::dev;

/// What an LED's `state` file reads: the level the holder last drove.
pub const LED_STATE_UNKNOWN: u8 = 0;
pub const LED_STATE_OFF: u8 = 1;
pub const LED_STATE_ON: u8 = 2;

/// An LED node from the board tree: its pin and which level lights it.
#[derive(Clone, Copy)]
pub struct LedNode {
    pub pin: PinRef,
    pub active_high: bool,
}

/// A button node from the board tree: its pin and the level read while
/// pressed.
#[derive(Clone, Copy)]
pub struct ButtonNode {
    pub pin: PinRef,
    pub active_high: bool,
}

/// An LED that owns its output and its silkscreen polarity, so `on` and
/// `off` mean the lit and dark the board's label promises whether the
/// pin is active-high or active-low.
pub struct Led<O: OutputPin> {
    out: O,
    active_high: bool,
    lit: bool,
    /// The registry entry this handle holds, released when it drops.
    dev: Option<&'static dev::Device>,
    /// Where the entry's `state` file reads from.
    state: Option<&'static AtomicU8>,
}

impl<O: OutputPin> Led<O> {
    /// Wrap an already-configured output; drives it off at once, so a
    /// freshly claimed LED starts dark whatever its polarity.
    pub fn new(out: O, active_high: bool) -> Self {
        let mut led = Led { out, active_high, lit: false, dev: None, state: None };
        led.off();
        led
    }

    fn record(&self) {
        if let Some(s) = self.state {
            s.store(if self.lit { LED_STATE_ON } else { LED_STATE_OFF }, Ordering::Relaxed);
        }
    }

    pub fn on(&mut self) {
        self.out.set_state(self.active_high);
        self.lit = true;
        self.record();
    }

    pub fn off(&mut self) {
        self.out.set_state(!self.active_high);
        self.lit = false;
        self.record();
    }

    pub fn toggle(&mut self) {
        self.out.toggle();
        self.lit = !self.lit;
        self.record();
    }
}

impl<O: OutputFromPin> Led<O> {
    /// Build from a tree node: configure the pin, adopt its polarity.
    pub fn bind(node: LedNode) -> Self {
        Self::new(O::output_from(node.pin), node.active_high)
    }

    /// As [`bind`](Self::bind), for a handle the registry hands out:
    /// the entry is released when the handle drops, and its `state`
    /// file follows what the handle drives.
    pub fn bind_registered(node: LedNode, dev: &'static dev::Device, state: &'static AtomicU8) -> Self {
        let mut led = Self::bind(node);
        led.dev = Some(dev);
        led.state = Some(state);
        led.record();
        led
    }
}

impl<O: OutputPin> Drop for Led<O> {
    fn drop(&mut self) {
        if let Some(d) = self.dev {
            dev::release(d);
        }
    }
}

/// A button that owns its input and knows which level means pressed.
pub struct Button<I: InputPin> {
    input: I,
    active_high: bool,
    /// The registry entry this handle holds, released when it drops.
    dev: Option<&'static dev::Device>,
}

impl<I: InputPin> Button<I> {
    /// Wrap an already-configured input.
    pub fn new(input: I, active_high: bool) -> Self {
        Button { input, active_high, dev: None }
    }

    pub fn is_pressed(&self) -> bool {
        self.input.is_high() == self.active_high
    }
}

impl<I: InputFromPin> Button<I> {
    /// Build from a tree node. The pin is pulled toward its released
    /// level, which is a no-op on a board with its own resistor and
    /// what a floating button needs.
    pub fn bind(node: ButtonNode) -> Self {
        let pull = if node.active_high { Pull::Down } else { Pull::Up };
        Self::new(I::input_from(node.pin, pull), node.active_high)
    }

    /// As [`bind`](Self::bind), for a handle the registry hands out:
    /// the entry is released when the handle drops.
    pub fn bind_registered(node: ButtonNode, dev: &'static dev::Device) -> Self {
        let mut b = Self::bind(node);
        b.dev = Some(dev);
        b
    }
}

impl<I: InputPin> Drop for Button<I> {
    fn drop(&mut self) {
        if let Some(d) = self.dev {
            dev::release(d);
        }
    }
}

impl<I: WaitEdge> Button<I> {
    /// Block the calling task until the next press.
    pub fn wait_press(&self) {
        self.input.wait_edge(self.active_high);
    }
}
