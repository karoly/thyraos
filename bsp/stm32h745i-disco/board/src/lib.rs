//! Board support for the STM32H745I-DISCO (UM2488, MB1381).
//!
//! Two layers:
//! - **Device tree** (`const` nodes, `dt::*` builders): the wiring as
//!   data, for platforms, drivers, and anything needing raw facts.
//! - **Owned devices** (`take_*` / [`Board::take`]): singleton, behavioral
//!   handles — take an [`Led`] and it's yours; a second take returns
//!   `None` instead of two tasks fighting over one pin.
//!
//! Clock rates state the post-`clocks::init` tree (400 MHz CPU /
//! 200 MHz HCLK / 100 MHz APB).

#![no_std]

use core::sync::atomic::{AtomicBool, Ordering};

use thyra_drivers::stm32h7::board_devices::{Button, Led};
use thyra_drivers::stm32h7::pins::{pb, pc, pd, pi, pj};
use thyra_hal::dt::{button, led, MemRegion, MmioNode, UartNode};

pub const APB1_HZ: u32 = 100_000_000;
pub const APB4_HZ: u32 = 100_000_000;

// ---- Device tree -----------------------------------------------------------

/// USART3 — hardwired to the ST-LINK V3E virtual COM port.
pub const CONSOLE: UartNode = UartNode {
    mmio: MmioNode { base: 0x4000_4800, irq: Some(39), clock_hz: APB1_HZ },
    reg_shift: 0,
};
pub const CONSOLE_TX: thyra_hal::dt::PinRef = pb(10).af(7);
pub const CONSOLE_RX: thyra_hal::dt::PinRef = pb(11).af(7);

/// Green user LED (silkscreen LD7 / "USER2"). Hardware-verified.
pub const LED_GREEN: thyra_hal::dt::LedNode = led(pj(2));
/// Red user LED (silkscreen LD6 / "USER1"). Hardware-verified.
pub const LED_RED: thyra_hal::dt::LedNode = led(pi(13));
/// B1 blue "USER" button: high while pressed. Hardware-verified.
pub const USER_BUTTON: thyra_hal::dt::ButtonNode = button(pc(13));

/// SRAM3, uncached on both cores: the cross-core communication area.
pub const SHARED_SRAM: MemRegion = MemRegion { base: 0x3004_0000, len: 0x8000 };
/// Layout within [`SHARED_SRAM`] (offsets shared by both images).
pub const LOG_RING_OFF: usize = 0x0000;
/// Start of the region handed to applications as `BootInfo::shared_ipc`.
pub const APP_IPC_OFF: usize = 0x1800;
/// The same RAM through the CM4's D2 alias.
pub const SHARED_SRAM_CM4: MemRegion = MemRegion { base: 0x1004_0000, len: 0x8000 };

/// I2C4 — the on-board bus: WM8994 audio codec (0x1a), FT5336 touch
/// controller (0x38), also routed to the Arduino header.
pub const I2C4: MmioNode = MmioNode { base: 0x5800_1C00, irq: None, clock_hz: APB4_HZ };
pub const I2C4_SCL: thyra_hal::dt::PinRef = pd(12).af(4);
pub const I2C4_SDA: thyra_hal::dt::PinRef = pd(13).af(4);

/// True random number generator.
pub const RNG: MmioNode = MmioNode { base: 0x4802_1800, irq: None, clock_hz: 48_000_000 };

// ---- Owned devices ---------------------------------------------------------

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

/// Everything at once, for main-style code that then hands devices out.
pub struct Board {
    pub led_green: Led,
    pub led_red: Led,
    pub user_button: Button,
}

impl Board {
    pub fn take() -> Option<Board> {
        Some(Board {
            led_green: take_led_green()?,
            led_red: take_led_red()?,
            user_button: take_user_button()?,
        })
    }
}
