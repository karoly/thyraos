//! Board support for the Infineon XMC4700 Relax Kit (board manual R1.x).
//!
//! Everything lives in `../board.dts` as data, compiled at build time
//! by `thyra-dtc`, including the generated `take_led`/`take_button`
//! ownership layer (the tree names its driver family). This file keeps
//! the one composed constant a flat tree cannot express and nothing
//! else.
//!
//! Clock note: `PERIPH_HZ` is the ROM's boot clock, MEASURED at
//! 36.6 MHz on silicon (documentation implies 24); the platform's PLL
//! bring-up replaces it with 144 MHz at runtime and falls back to it,
//! loudly, if the PLL does not lock.

#![no_std]

include!(concat!(env!("OUT_DIR"), "/board_dt.rs"));

/// The same tree as a flattened device tree blob: platforms hand its
/// address to the kernel as `BootInfo::dtb` for the `/dt` namespace.
pub const DTB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/board.dtb"));

/// The microSD slot's six pins in controller order (CLK, CMD, DAT0..3);
/// the SDMMC owns them through hardware control (HWSEL), so there is no
/// ALT function to name.
pub const SD_PINS: [thyra_hal::dt::PinRef; 6] =
    [SD_CLK, SD_CMD, SD_DAT0, SD_DAT1, SD_DAT2, SD_DAT3];
