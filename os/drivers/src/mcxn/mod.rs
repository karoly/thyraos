//! NXP MCX N-series peripheral drivers (MCXN947, Cortex-M33 core 0).
//!
//! The MCX N is an LPC55 that went to a Kinetis school: the system
//! controller keeps the LPC's set/clear clock gates and Flexcomm
//! clock muxes, but the main clock is chosen in an SCG block, the
//! pins are muxed per port in PCR words, the GPIO is the Kinetis
//! PDOR/PSOR/PCOR/PTOR/PDIR/PDDR set, and each LP_FLEXCOMM hosts a
//! Kinetis LPUART rather than the LPC's Flexcomm USART. Every offset
//! and bit here comes from `MCXN947_cm33_core0.h` in NXP's MCUXpresso
//! SDK, the sequences from its `fsl_clock.c`, and the pin and clock
//! choices from the FRDM-MCXN947 board files beside them.
//!
//! Addresses are the non-secure aliases (0x4xxx_xxxx), which is what
//! NXP's own header selects for a build without CMSE: the core comes
//! out of the boot ROM in the Secure state with the SAU off and
//! reaches both aliases.
//!
//! Enough for a console and the board contract today: gates, the
//! clock tree as far as FRO_HF, PORT, GPIO and an LPUART. The PLL,
//! the pin interrupts, DMA and the rest of the part come later, each
//! proven on the board first.

pub mod adc;
pub mod crc;
pub mod ctimer;
pub mod dma;
pub mod eth;
pub mod flexcan;
pub mod flexspi;
pub mod freqme;
pub mod gpio;
pub mod gpioirq;
pub mod i3c;
pub mod lpi2c;
pub mod lpspi;
pub mod lpuart;
pub mod npu;
pub mod port;
pub mod rtc;
pub mod syscon;
pub mod wwdt;
