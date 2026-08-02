//! STM32H7-family peripheral drivers (registers per RM0399).
//!
//! Driver matrix: GPIO, EXTI, RNG, I2C, SPI here; USART lives in
//! [`crate::stm32_usart`]. Planned: TIM/PWM, ADC, DAC, DMA, SDMMC, FDCAN,
//! ETH, USB, RTC, IWDG — the pattern to copy is in any module here:
//! plain MMIO, RCC enable helper, `thyra_hal` trait impls, and (where
//! interrupts matter) integration with the kernel's NVIC/semaphore
//! machinery instead of busy-waiting.

pub mod adc;
pub mod board_devices;
pub mod crc;
pub mod dma;
pub mod exti;
pub mod gpio;
pub mod i2c;
pub mod pins;
pub mod rcc;
pub mod rng;
pub mod tim;
pub mod spi;
