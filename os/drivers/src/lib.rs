//! Portable device drivers. MMIO base addresses come from the platform.

#![no_std]

#[cfg(test)]
extern crate std;

pub mod bcm43xx;
pub mod bitbang_spi;
pub mod ft5336;
pub mod nrf53;
pub mod pfuze3000;
pub mod phy;
pub mod rtt;
pub mod gicv2;
pub mod ncring;
pub mod gicv3;
pub mod imx7;
pub mod lpc55;
pub mod pl011;
pub mod rtd16xx;
pub mod sd;
pub mod spinor;
pub mod stm32_usart;
pub mod stm32h7;
pub mod xmc4;
pub mod uart16550;
pub mod uarths;
