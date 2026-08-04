//! Board support for the STM32H745I-DISCO (UM2488, MB1381).
//!
//! The wiring lives in `../board.dts` as data, compiled at build time
//! by `thyra-dtc` into the consts this crate exports: device-tree
//! nodes, pin references, the core and memory tables. A typo in the
//! tree fails the build, never the boot. This file keeps what a tree
//! cannot express: the **owned device** layer (`take_*` singletons),
//! where taking an [`Led`] makes it yours and a second take returns
//! `None` instead of two tasks fighting over one pin.

#![no_std]

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_drivers::stm32h7::board_devices::{Button, Led};

include!(concat!(env!("OUT_DIR"), "/board_dt.rs"));

/// The same tree as a flattened device tree blob, compiled from
/// board.dts alongside the consts above. Platforms hand its address to
/// the kernel as `BootInfo::dtb`, so `dt` and the `/dt` namespace show
/// this board exactly the way a firmware-passed tree would.
pub const DTB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/board.dtb"));

// ---- Owned devices ---------------------------------------------------------

static LEDS_TAKEN: AtomicU32 = AtomicU32::new(0);
static BUTTONS_TAKEN: AtomicU32 = AtomicU32::new(0);

fn claim(taken: &AtomicU32, i: usize, count: usize) -> bool {
    i < count && taken.fetch_or(1 << i, Ordering::AcqRel) & (1 << i) == 0
}

/// Claim the LED at silkscreen index `i` ([`LED_NAMES`]); `None` if it
/// does not exist or is already owned.
pub fn take_led(i: usize) -> Option<Led> {
    claim(&LEDS_TAKEN, i, LED_NAMES.len()).then(|| Led::bind(LED_NODES[i]))
}

/// Claim the button at silkscreen index `i` ([`BUTTON_NAMES`]).
pub fn take_button(i: usize) -> Option<Button> {
    claim(&BUTTONS_TAKEN, i, BUTTON_NAMES.len()).then(|| Button::bind(BUTTON_NODES[i]))
}
