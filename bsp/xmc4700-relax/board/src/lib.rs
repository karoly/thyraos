//! Board support for the Infineon XMC4700 Relax Kit (board manual R1.x).
//!
//! Clocking note: ThyraOS currently runs the boot clock (24 MHz fOFI);
//! the 144 MHz PLL bring-up is a follow-up. Pin facts marked VERIFY are
//! re-checked against the board at bring-up.

#![no_std]

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_drivers::xmc4::board_devices::{Button, Led};
use thyra_drivers::xmc4::pins::{p1, p15, p3, p4, p5};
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

/// microSD slot on the SDMMC controller (board manual Table 9). The
/// SDMMC owns these through hardware control (HWSEL = HW0), not an ALT
/// function; roles: CLK P3.6, CMD P3.5, DAT0 P4.0, DAT1 P1.6, DAT2 P1.7,
/// DAT3 P4.1.
pub const SD_PINS: [thyra_hal::dt::PinRef; 6] = [p3(6), p3(5), p4(0), p1(6), p1(7), p4(1)];

// The single core, for `lscore`. 144 MHz is what `clocks::init` sets up.
thyra_hal::cpus! {
    cluster CM4 { CM4_0 { arch: "armv7e-m", mhz: 144 } }
}

// Devices are named by their SILKSCREEN label, not by colour: what a
// datasheet calls "the green LED" is whatever the assembler fitted, and
// the label printed next to the part is the only thing a user can match
// against the board in front of them.

/// User LEDs, in silkscreen order.
pub const LED_NAMES: [&str; 2] = ["LED1", "LED2"];
pub const LED_NODES: [thyra_hal::dt::LedNode; 2] = [led(p5(9)), led(p5(8))];

/// User buttons, in silkscreen order (pressed = low). Both live on the
/// analog port P15, whose digital input stage the GPIO driver enables via
/// PDISC; without that they read a constant level forever.
pub const BUTTON_NAMES: [&str; 2] = ["BUTTON1", "BUTTON2"];
pub const BUTTON_NODES: [thyra_hal::dt::ButtonNode; 2] = [
    button(p15(13)).active_low(),
    button(p15(12)).active_low(),
];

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
