//! Board support for the Infineon XMC4700 Relax Kit (board manual R1.x).
//!
//! The wiring lives in `../board.dts` as data, compiled at build time by
//! `thyra-dtc` into the consts this crate exports (console, SD pins,
//! LEDs/buttons, cores, memory map). A typo in the tree fails the
//! build, never the boot. This file keeps what a tree cannot express:
//! the owned-device layer (`take_*` singletons) and the one composed
//! constant below.
//!
//! Clock note: `PERIPH_HZ` is the ROM's boot clock, MEASURED at
//! 36.6 MHz on silicon (documentation implies 24); the platform's PLL
//! bring-up replaces it with 144 MHz at runtime and falls back to it,
//! loudly, if the PLL does not lock.

#![no_std]

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_drivers::xmc4::board_devices::{Button, Led};

include!(concat!(env!("OUT_DIR"), "/board_dt.rs"));

/// The same tree as a flattened device tree blob: platforms hand its
/// address to the kernel as `BootInfo::dtb` for the `/dt` namespace.
pub const DTB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/board.dtb"));

/// The microSD slot's six pins in controller order (CLK, CMD, DAT0..3);
/// the SDMMC owns them through hardware control (HWSEL), so there is no
/// ALT function to name.
pub const SD_PINS: [thyra_hal::dt::PinRef; 6] =
    [SD_CLK, SD_CMD, SD_DAT0, SD_DAT1, SD_DAT2, SD_DAT3];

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
    claim(&BUTTONS_TAKEN, i, BUTTON_NODES.len()).then(|| Button::bind(BUTTON_NODES[i]))
}
