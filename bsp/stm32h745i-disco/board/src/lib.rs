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

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_drivers::stm32h7::board_devices::{Button, Led};
use thyra_drivers::stm32h7::pins::{pa, pb, pc, pd, pf, pg, pi, pj};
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

// Named by silkscreen label, not colour: the printed label is the only
// thing a user can match against the board in front of them. All three
// devices are hardware-verified.

/// User LEDs in silkscreen order: LD6 = PI13, LD7 = PJ2.
pub const LED_NAMES: [&str; 2] = ["LD6", "LD7"];
pub const LED_NODES: [thyra_hal::dt::LedNode; 2] = [led(pi(13)), led(pj(2))];

/// B1 "USER" button (blue), high while pressed.
pub const BUTTON_NAMES: [&str; 1] = ["B1"];
pub const BUTTON_NODES: [thyra_hal::dt::ButtonNode; 1] = [button(pc(13))];

// Both cores. Clocks are the post-`clocks::init` tree the CM7 sets up:
// PLL1 gives 400 MHz to the CM7, and the CM4's D2 domain runs at
// HCLK = 200 MHz. Each core is its own cluster so a task can name the AMP
// peer as `cluster(cpu::CM4)`.
thyra_hal::cpus! {
    cluster CM7 { CM7_0 { arch: "armv7e-m", mhz: 400 } }
    cluster CM4 { CM4_0 { arch: "armv7e-m", mhz: 200 } }
}

/// STM32H745XI memory map for `lsmem`: 2 MB flash in two banks, and
/// ~1 MB of RAM spread over TCM, AXI and the D2/D3 SRAMs. Speeds are the
/// domain each sits on — TCM is core-speed by construction, the rest
/// follow their bus.
pub const MEMORIES: [thyra_hal::dt::MemNode; 8] = [
    m("FLASH", thyra_hal::dt::MemKind::Flash, 0x0800_0000, 2 * 1024 * 1024, ""),
    m("ITCM", thyra_hal::dt::MemKind::Tcm, 0x0000_0000, 64 * 1024, "core clock"),
    m("DTCM", thyra_hal::dt::MemKind::Tcm, 0x2000_0000, 128 * 1024, "core clock"),
    m("AXI SRAM", thyra_hal::dt::MemKind::Sram, 0x2400_0000, 512 * 1024, "200 MHz"),
    m("SRAM1", thyra_hal::dt::MemKind::Sram, 0x3000_0000, 128 * 1024, "200 MHz"),
    m("SRAM2", thyra_hal::dt::MemKind::Sram, 0x3002_0000, 128 * 1024, "200 MHz"),
    m("SRAM3", thyra_hal::dt::MemKind::Sram, 0x3004_0000, 32 * 1024, "200 MHz"),
    m("SRAM4", thyra_hal::dt::MemKind::Sram, 0x3800_0000, 64 * 1024, "200 MHz"),
];

const fn m(
    name: &'static str,
    kind: thyra_hal::dt::MemKind,
    base: usize,
    len: usize,
    speed: &'static str,
) -> thyra_hal::dt::MemNode {
    thyra_hal::dt::MemNode { name, kind, base, len, speed }
}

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

/// Arduino-header pin D5 = PA8, free by default and TIM1_CH1's pad
/// (AF1): the PWM bench pin, self-measured by sampling the pad.
pub const ARDUINO_D5_TIM1_CH1: thyra_hal::dt::PinRef = pa(8).af(1);

/// DAC1_OUT1's fixed pad, PA4, routed nowhere on this board (not even
/// the headers), so the DAC → ADC1 INP18 pad loopback needs no wiring.
pub const DAC1_OUT1: thyra_hal::dt::PinRef = pa(4);
/// The ADC1 channel sharing that pad.
pub const DAC1_OUT1_ADC1_CH: u8 = 18;

/// On-board 4 GB eMMC on SDMMC1. 1-bit identification/read needs only
/// CK, CMD and D0; the full 8-bit bus adds PC9-PC11, PB8/PB9, PC6/PC7.
/// (Pin set per the ST BSP and UM2488, AF12 throughout.)
pub const EMMC_CK: thyra_hal::dt::PinRef = pc(12).af(12);
pub const EMMC_CMD: thyra_hal::dt::PinRef = pd(2).af(12);
pub const EMMC_D0: thyra_hal::dt::PinRef = pc(8).af(12);

/// MT25TL01G NOR flash (two stacked 512 Mbit dice) on QUADSPI. The
/// one-line identification path: command out on BK1_IO0, data back on
/// BK1_IO1. Per-pin AFs differ (ST's dialect, verified in the BSP).
pub const QSPI_CLK: thyra_hal::dt::PinRef = pf(10).af(9);
pub const QSPI_NCS: thyra_hal::dt::PinRef = pg(6).af(10);
pub const QSPI_BK1_IO0: thyra_hal::dt::PinRef = pd(11).af(9);
pub const QSPI_BK1_IO1: thyra_hal::dt::PinRef = pf(9).af(10);

// ---- Owned devices ---------------------------------------------------------

static LEDS_TAKEN: AtomicU32 = AtomicU32::new(0);
static BUTTONS_TAKEN: AtomicU32 = AtomicU32::new(0);

fn claim(taken: &AtomicU32, i: usize, count: usize) -> bool {
    i < count && taken.fetch_or(1 << i, Ordering::AcqRel) & (1 << i) == 0
}

/// Claim the LED at silkscreen index `i` ([`LED_NAMES`]); `None` if it
/// does not exist or is already owned.
pub fn take_led(i: usize) -> Option<Led> {
    claim(&LEDS_TAKEN, i, LED_NAMES.len()).then(|| Led::bind(LED_NODES[i]))
}

/// Claim the button at silkscreen index `i` ([`BUTTON_NAMES`]).
pub fn take_button(i: usize) -> Option<Button> {
    claim(&BUTTONS_TAKEN, i, BUTTON_NAMES.len()).then(|| Button::bind(BUTTON_NODES[i]))
}
