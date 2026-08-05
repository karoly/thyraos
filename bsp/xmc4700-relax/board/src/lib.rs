//! Infineon XMC4700 Relax Kit: the board IS `../board.dts`; this crate
//! is its compiled form, plus the one composed constant a flat tree
//! cannot express.
//!
//! Clock note: `PERIPH_HZ` is the ROM's boot clock, MEASURED at
//! 36.6 MHz on silicon (documentation implies 24); the platform's PLL
//! bring-up replaces it with 144 MHz at runtime and falls back to it,
//! loudly, if the PLL does not lock.

#![no_std]

thyra_hal::board_from_dts!();

/// The microSD slot's six pins in controller order (CLK, CMD, DAT0..3);
/// the SDMMC owns them through hardware control (HWSEL), so there is no
/// ALT function to name.
pub const SD_PINS: [thyra_hal::dt::PinRef; 6] =
    [SD_CLK, SD_CMD, SD_DAT0, SD_DAT1, SD_DAT2, SD_DAT3];
