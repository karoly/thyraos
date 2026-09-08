//! Board-device shell commands: `led` and `button`.
//!
//! Written against the board contract (`take_led`, `take_button`,
//! `LED_NAMES`, `BUTTON_NAMES`; see `bsp/current/src/lib.rs`), so any
//! board that follows it gets these commands by enabling the
//! `board-devices` feature; the `Led`/`Button` types are the board's
//! own. Devices are claimed lazily on first use and then owned by
//! the shell, which is why an example that also wants the LEDs (like
//! `hal-demo`) is a separate image.

use board_current as board;
use board::{Button, Led};
use thyra_kernel::prelude::*;
use thyra_kernel::sync::Mutex;

// Devices are addressed by index or by their SILKSCREEN label (the board
// crate owns both), never by colour, which nobody can verify from code.
const MAX_DEVICES: usize = 4;

static LEDS: Mutex<[Option<Led>; MAX_DEVICES]> = Mutex::new([None, None, None, None]);
static BUTTONS: Mutex<[Option<Button>; MAX_DEVICES]> = Mutex::new([None, None, None, None]);

/// Resolve "0" or "LED1" (case-insensitively) to an index.
fn resolve(which: &str, names: &[&str]) -> Option<usize> {
    if let Ok(i) = which.parse::<usize>() {
        return (i < names.len()).then_some(i);
    }
    names.iter().position(|n| n.eq_ignore_ascii_case(which))
}

/// The API table's LED backend: same lazy claim, same slots as the
/// `led` command, so apps and the shell share one ownership picture.
/// Registered by benches that run a devreg task (the DISCO's today);
/// unused, not wrong, on boards that have not wired it yet.
#[allow(dead_code)]
pub fn led_hook(index: u32, on: bool) -> bool {
    let i = index as usize;
    if i >= board::LED_NAMES.len() {
        return false;
    }
    let mut slot = LEDS.lock();
    if slot[i].is_none() {
        slot[i] = board::take_led(i);
    }
    match slot[i].as_mut() {
        Some(led) => {
            if on {
                led.on()
            } else {
                led.off()
            }
            true
        }
        None => false,
    }
}

/// Install the API table's LED backend once at boot, so apps drive the
/// LEDs through the same slots as the `led` command. This used to ride
/// in each board's storage devreg task; it belongs with the LED code,
/// which is example (board-devices) territory, not platform bring-up.
// Both cores: on an AMP board the peer runs remotely-spawned apps that
// want the LEDs too, so it installs the same hook (claims are per-image).
#[task(name = "led-hook", prio = 1, stack = 1024, on = cores(0, 1))]
fn install_led_hook(_: usize) {
    thyra_kernel::api::set_led_hook(led_hook);
}

thyra_cmd::command!("led", "led [<id>|<name>] on|off|toggle", |args| {
    let mut w = args.split_whitespace();
    let (which, action) = (w.next(), w.next());

    let Some(which) = which else {
        kprintln!("leds (silkscreen names):");
        for (i, n) in board::LED_NAMES.iter().enumerate() {
            kprintln!("  {i} {n}");
        }
        return kprintln!("usage: led <id|name> on|off|toggle");
    };
    let Some(idx) = resolve(which, &board::LED_NAMES) else {
        return kprintln!("no such led '{which}' (try: led)");
    };

    let mut slot = LEDS.lock();
    if slot[idx].is_none() {
        slot[idx] = board::take_led(idx);
    }
    let Some(led) = slot[idx].as_mut() else {
        return kprintln!("{}: already claimed by another task", board::LED_NAMES[idx]);
    };
    match action {
        Some("on") => led.on(),
        Some("off") => led.off(),
        Some("toggle") | None => led.toggle(),
        _ => return kprintln!("usage: led <id|name> on|off|toggle"),
    }
    kprintln!("{}: {}", board::LED_NAMES[idx], action.unwrap_or("toggle"));
});

thyra_cmd::command!("button", "button [<id>|<name>] [wait]: read its state, or wait for a press", |args| {
    fn list() {
        kprintln!("buttons (silkscreen names):");
        for (i, n) in board::BUTTON_NAMES.iter().enumerate() {
            kprintln!("  {i} {n}");
        }
    }

    // Bare `button` lists what the board has, mirroring `led`.
    let mut w = args.split_whitespace();
    let Some(which) = w.next() else {
        list();
        return kprintln!("usage: button <id|name> [wait]");
    };
    let wait = w.next() == Some("wait");
    let Some(idx) = resolve(which, &board::BUTTON_NAMES) else {
        kprintln!("no such button '{which}'");
        return list();
    };
    let mut slot = BUTTONS.lock();
    if slot[idx].is_none() {
        slot[idx] = board::take_button(idx);
    }
    match slot[idx].as_ref() {
        None => kprintln!("{}: already claimed by another task", board::BUTTON_NAMES[idx]),
        // Parks the shell until the next press, however the board
        // wakes on one: a pin interrupt where there is a driver, a
        // poll at tick rate where there is not.
        Some(b) if wait => {
            kprintln!("{}: waiting for a press", board::BUTTON_NAMES[idx]);
            b.wait_press();
            kprintln!("{}: pressed", board::BUTTON_NAMES[idx]);
        }
        Some(b) => kprintln!(
            "{}: {}",
            board::BUTTON_NAMES[idx],
            if b.is_pressed() { "pressed" } else { "released" }
        ),
    }
});
