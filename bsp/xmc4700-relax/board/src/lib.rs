//! Board support for the Infineon XMC4700 Relax Kit (board manual R1.x).
//!
//! Clocking note: ThyraOS currently runs the boot clock (24 MHz fOFI);
//! the 144 MHz PLL bring-up is a follow-up. Pin facts marked VERIFY are
//! re-checked against the board at bring-up.

#![no_std]

use core::sync::atomic::{AtomicBool, Ordering};

use thyra_drivers::xmc4::board_devices::{Button, Led};
use thyra_drivers::xmc4::pins::{p1, p15, p5};
use thyra_hal::dt::{button, led, MmioNode, UartNode};

/// Effective CPU/peripheral clock as left by the boot ROM.
///
/// MEASURED on silicon, not inherited from documentation: counting kernel
/// ticks over 60 s (RVR programmed from a 24 MHz assumption) gave 152.6 Hz
/// instead of 100 Hz → 36.6 MHz, and a 0x55 stream programmed for 115200
/// decoded cleanly at 172800 (the same 1.5x). XMCLib's `OFI_FREQUENCY`
/// says 24 MHz, so the ROM evidently leaves a different tree up; the SCU
/// clock registers read back as zeros/unreadable over SWD, so we trust
/// the measurement. Explicit PLL bring-up (144 MHz) is the follow-up that
/// replaces this constant with a configured value.
pub const PERIPH_HZ: u32 = 36_600_000;

/// Debug UART: USIC0_CH0 → on-board J-Link virtual COM (115200 8N1).
pub const CONSOLE: UartNode = UartNode {
    mmio: MmioNode { base: 0x4003_0000, irq: None, clock_hz: PERIPH_HZ },
    reg_shift: 0,
};
/// P1.5 = U0C0.DOUT0 on ALT2.
pub const CONSOLE_TX: thyra_hal::dt::PinRef = p1(5).af(2);
/// P1.4 = U0C0.DX0B (input mux source 1). VERIFY.
pub const CONSOLE_RX: thyra_hal::dt::PinRef = p1(4);
pub const CONSOLE_DX0_SOURCE: u8 = 1; // DX0B

/// LED1 (P5.9) / LED2 (P5.8) — mapped onto the green/red contract names.
pub const LED_GREEN: thyra_hal::dt::LedNode = led(p5(9));
pub const LED_RED: thyra_hal::dt::LedNode = led(p5(8));
/// BUTTON1 on P15.13, pressed = low. VERIFY.
pub const USER_BUTTON: thyra_hal::dt::ButtonNode = button(p15(13)).active_low();

macro_rules! singleton {
    ($take:ident, $ty:ty, $bind:expr) => {
        pub fn $take() -> Option<$ty> {
            static TAKEN: AtomicBool = AtomicBool::new(false);
            if TAKEN.swap(true, Ordering::AcqRel) {
                None
            } else {
                Some($bind)
            }
        }
    };
}

singleton!(take_led_green, Led, Led::bind(LED_GREEN));
singleton!(take_led_red, Led, Led::bind(LED_RED));
singleton!(take_user_button, Button, Button::bind(USER_BUTTON));
