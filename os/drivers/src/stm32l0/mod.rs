//! STM32L0 (Cortex-M0+) support: the clock tree, the IOPORT GPIOs and
//! the reset/clock control bits that switch them on.
//!
//! The peripherals themselves are largely the ones the rest of this
//! family carries, which is why there is no USART here: the L0's
//! register map for it is the same modern USART as the H7's, and
//! [`crate::stm32_usart`] drives both. What is genuinely different on
//! this part is where the GPIOs live (a dedicated IOPORT bus rather
//! than an AHB slot), how they are clocked, and the fact that the core
//! wakes on a 2 MHz oscillator rather than something usable.
//!
//! Facts are from ST's CMSIS device header for the part
//! (`stm32l053xx.h`) and RM0367; anything measured on the board says so
//! at the point it is used.

pub mod clocks;
pub mod gpio;
pub mod rcc;
pub mod spi;
