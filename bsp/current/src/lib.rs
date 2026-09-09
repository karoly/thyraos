//! The board this image is being built for. The platform crate selects
//! it by cargo feature; this crate's build step compiles that board's
//! `board.dts`, and every consumer writes `use board_current as board;`
//! without ever naming a concrete board. There are no per-board
//! crates: a board IS its tree.
//!
//! **Board contract**: for the shared examples to compile, a tree
//! provides (as applicable):
//!
//! - `CONSOLE` (+`CONSOLE_TX`/`CONSOLE_RX`): console UART node and pins
//! - `LED_NAMES`/`LED_NODES`/`take_led(i)`, `BUTTON_*`/`take_button(i)`:
//!   user devices in SILKSCREEN order, named by printed label, with the
//!   generated single-ownership layer (`thyra,driver-family`), and the
//!   `Led`/`Button` aliases those hand out (`bsp/devices` over the
//!   family's pins)
//! - `SHARED_SRAM`, `LOG_RING_OFF`, `APP_IPC_OFF`: AMP targets only
//!
//! Boards without a device simply omit it; consumers gate on what they
//! use.

#![no_std]

thyra_hal::board_from_dts!();

include!(concat!(env!("OUT_DIR"), "/board_devices.rs"));
