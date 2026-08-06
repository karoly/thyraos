//! STM32H7-family peripheral drivers (registers per RM0399).
//!
//! Driver matrix: GPIO, EXTI, RNG, I2C, SPI, ADC, DAC, TIM/PWM, DMA,
//! CRC, RTC, IWDG, HSEM, SDMMC (eMMC), QUADSPI, FMC (SDRAM), LTDC,
//! DMA2D, ETH (MDIO so far) here; USART lives in
//! [`crate::stm32_usart`]. Planned: FDCAN, USB. The pattern to
//! copy is in any module here: plain MMIO, RCC enable helper,
//! `thyra_hal` trait impls, and (where interrupts matter) integration
//! with the kernel's NVIC/semaphore machinery instead of busy-waiting.

pub mod adc;
pub mod board_devices;
pub mod cpuclk;
pub mod crc;
pub mod dac;
pub mod dma;
pub mod dma2d;
pub mod eth;
pub mod exti;
pub mod fmc;
pub mod gpio;
pub mod hsem;
pub mod i2c;
pub mod iwdg;
pub mod ltdc;
pub mod pins;
pub mod quadspi;
pub mod rcc;
pub mod rng;
pub mod rtc;
pub mod sdmmc;
pub mod tim;
pub mod spi;
