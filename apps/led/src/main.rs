//! `led`: light one of the board's LEDs, or list the ones it has.
//!
//! A program rather than a shell command, and it closes a real gap: the
//! LEDs have always been registered devices on every image, but the
//! command that drove them lived in an example crate that no board
//! builds by default. So a board could show you `led0` in `/dev` and
//! offer no way to turn it on.
//!
//! It asks the device registry what exists rather than being told at
//! build time, so it works on any board without knowing which, and
//! takes the name on the board as readily as an index: "led GREEN off"
//! is what someone looking at it wants to type.

#![no_std]
#![no_main]

use thyra_api::{Api, ThyraApi};

/// Exit statuses, in the Unix sense: zero worked, anything else did not
/// and says roughly how.
const OK: i32 = 0;
const USAGE: i32 = 2;
const NO_SUCH_LED: i32 = 3;
const REFUSED: i32 = 4;

/// The most devices worth walking looking for LEDs.
const SCAN: u32 = 32;

/// Calls `f` with the index and info of each LED the registry holds.
/// The index is the LED's own, counted in registration order, which is
/// what `led_set` takes and what the silkscreen numbering follows.
fn each_led(api: &Api, mut f: impl FnMut(u32, &thyra_api::AbiDeviceInfo)) {
    let mut led = 0;
    for i in 0..SCAN {
        let Some(d) = api.device_info(i) else { break };
        if d.class() == "led" {
            f(led, &d);
            led += 1;
        }
    }
}

fn print_u32(api: &Api, mut n: u32) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    api.print(core::str::from_utf8(&buf[i..]).unwrap_or("?"));
}

// The loader passes a table it owns and keeps alive for the
// program's life; that is the entry point's contract, and the
// pointer is checked below before anything is read through it.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn app_main(raw: *const ThyraApi) -> i32 {
    // SAFETY: the loader passes the kernel's live table.
    let Ok(api) = (unsafe { Api::from_raw(raw) }) else {
        return 1;
    };
    let mut buf = [0u8; 64];
    let args = api.args(&mut buf);
    let mut words = args.split_whitespace();
    let (which, action) = (words.next(), words.next());

    // No arguments: say what this board has. Listing is not a failure,
    // so it exits zero.
    let Some(which) = which else {
        let mut any = false;
        each_led(&api, |i, d| {
            any = true;
            api.print("  ");
            print_u32(&api, i);
            api.print("  ");
            api.print(d.name());
            api.print("  ");
            api.print(d.info());
            api.print("\n");
        });
        if !any {
            api.print("no LEDs on this board\n");
        } else {
            api.print("usage: led <index> on|off\n");
        }
        return OK;
    };

    let Some(action) = action else {
        api.print("usage: led <index> on|off\n");
        return USAGE;
    };
    let on = match action {
        "on" => true,
        "off" => false,
        // No `toggle`: reading an LED back needs something the ABI does
        // not carry, and guessing at the current state would be worse
        // than not offering it.
        _ => {
            api.print("led: expected on or off\n");
            return USAGE;
        }
    };

    // By index, or by the name on the board, since "led GREEN off" is
    // what someone looking at it actually wants to type. The device
    // tree's label leads the info line, and that label is the
    // silkscreen name, so this accepts what is printed next to the
    // light.
    let mut target = which.parse::<u32>().ok();
    if target.is_none() {
        each_led(&api, |i, d| {
            let name = d.info().split(' ').next().unwrap_or("");
            if !name.is_empty() && name.eq_ignore_ascii_case(which) {
                target = Some(i);
            }
        });
    }
    let Some(target) = target else {
        api.print("led: no LED called '");
        api.print(which);
        api.print("' (run `led` for the list)\n");
        return NO_SUCH_LED;
    };

    match api.led_set(target, on) {
        Ok(()) => OK,
        Err(_) => {
            // The index was out of range, or this image has no LED
            // backend at all: either way the light did not change, and
            // saying so is the point of an exit status.
            api.print("led: refused\n");
            REFUSED
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
