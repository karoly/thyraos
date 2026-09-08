//! Infineon XMC4-family peripheral drivers (XMC4700 RM).
//!
//! Vendor dialect: pins are named `P5.9`-style, see [`pins`]. The USIC
//! is Infineon's shape-shifting serial engine; [`usic_uart`] configures a
//! channel as a plain UART (ASC mode).
//!
//! Register offsets follow the XMC4700 reference manual / CMSIS headers;
//! facts marked VERIFY are re-checked at bring-up.

pub mod board_devices;
pub mod can;
pub mod ccu4;
pub mod ccu8;
pub mod cpuclk;
pub mod dts;
pub mod eru;
pub mod eth;
pub mod fce;
pub mod gpdma;
pub mod gpio;
pub mod pins;
pub mod rtc;
pub mod scu;
pub mod sdmmc;
pub mod usic_spi;
pub mod usic_uart;
pub mod wdt;
