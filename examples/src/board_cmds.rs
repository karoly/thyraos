//! Board-device shell commands: `led` and `button`.
//!
//! Written against the board contract (`take_led_green`, `take_led_red`,
//! `take_user_button` — see `bsp/current/src/lib.rs`), so any board that
//! follows it gets these commands by enabling the `board-devices`
//! feature. Devices are claimed lazily on first use and then owned by
//! the shell, which is why an example that also wants the LEDs (like
//! `hal-demo`) is a separate image.

use board_current as board;
use thyra_kernel::prelude::*;
use thyra_kernel::sync::Mutex;

#[cfg(feature = "stm32h7-bench")]
use thyra_drivers::stm32h7::board_devices::{Button, Led};
#[cfg(feature = "xmc4-bench")]
use thyra_drivers::xmc4::board_devices::{Button, Led};

const LED_NAMES: [&str; 2] = ["green", "red"];

static LEDS: Mutex<Option<[Led; 2]>> = Mutex::new(None);
static BUTTON: Mutex<Option<Button>> = Mutex::new(None);

fn with_leds<R>(f: impl FnOnce(&mut [Led; 2]) -> R) -> Option<R> {
    let mut guard = LEDS.lock();
    if guard.is_none() {
        *guard = Some([board::take_led_green()?, board::take_led_red()?]);
    }
    guard.as_mut().map(f)
}

thyra_kernel::command!("led", "led [<id>|<name>] on|off|toggle", |args| {
    let mut w = args.split_whitespace();
    let which = w.next();
    let action = w.next();

    let Some(which) = which else {
        kprintln!("leds:");
        for (i, n) in LED_NAMES.iter().enumerate() {
            kprintln!("  {i} {n}");
        }
        return kprintln!("usage: led <id|name> on|off|toggle");
    };
    let idx = which
        .parse::<usize>()
        .ok()
        .or_else(|| LED_NAMES.iter().position(|n| *n == which));
    let Some(idx) = idx.filter(|i| *i < LED_NAMES.len()) else {
        return kprintln!("no such led '{which}' (try: led)");
    };

    let done = with_leds(|leds| match action {
        Some("on") => {
            leds[idx].on();
            true
        }
        Some("off") => {
            leds[idx].off();
            true
        }
        Some("toggle") | None => {
            leds[idx].toggle();
            true
        }
        _ => false,
    });
    match done {
        None => kprintln!("led {idx}: already claimed by another task"),
        Some(false) => kprintln!("usage: led <id|name> on|off|toggle"),
        Some(true) => kprintln!("led {} ({}): {}", idx, LED_NAMES[idx], action.unwrap_or("toggle")),
    }
});

thyra_kernel::command!("button", "button [<id>]: read the button state", |args| {
    let idx = args.trim().parse::<usize>().unwrap_or(0);
    if idx != 0 {
        return kprintln!("no such button {idx} (this board has 1)");
    }
    let mut guard = BUTTON.lock();
    if guard.is_none() {
        *guard = board::take_user_button();
    }
    match guard.as_ref() {
        None => kprintln!("button 0: already claimed by another task"),
        Some(b) => kprintln!(
            "button 0 (user): {}",
            if b.is_pressed() { "PRESSED" } else { "released" }
        ),
    }
});
