//! NXP LPC55-family peripheral drivers (LPC55S69, Cortex-M33 core 0).
//!
//! Addresses are the non-secure aliases (0x4xxx_xxxx), which is what
//! NXP's own header selects for a build without CMSE: the core comes
//! out of the boot ROM in the Secure state with the SAU off, and a
//! secure core reaches both aliases. Every offset and bit here comes
//! from `LPC55S69_cm33_core0.h` in NXP's MCUXpresso SDK, and the pin
//! and clock choices from the LPCXpresso55S69 board files beside it.
//!
//! Enough for a console and the board contract today: the system
//! controller's gates and resets, IOCON pin muxing, GPIO, and a
//! Flexcomm as a USART. The FROHF clock, DMA, the second core and the
//! rest of the part come later, each proven on the board first.

pub mod adc;
pub mod crc;
pub mod ctimer;
pub mod dma;
pub mod freqme;
pub mod gpio;
pub mod hashcrypt;
pub mod flashctl;
pub mod i2c;
pub mod iocon;
pub mod pint;
pub mod rng;
pub mod rtc;
pub mod sdif;
pub mod spi;
pub mod syscon;
pub mod usart;
pub mod wwdt;
