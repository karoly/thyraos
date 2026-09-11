//! The first loadable ThyraOS application. Everything it can do comes
//! through the API table it receives; it links `thyra-api` and nothing
//! else, and it is deliberately heavy on statics, string references
//! and function-pointer tables: exactly the things load-time
//! relocation must get right, so a wrong fixup fails loudly here.

#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_api::{Api, ThyraApi};

static GREETING: &str = "app(hello): loaded, relocated, running\n";
static NUMBERS: [u32; 4] = [10, 20, 30, 40];
static RUNS: AtomicU32 = AtomicU32::new(0);

type Op = fn(u32) -> u32;
/// A vtable-shaped static: function pointers AND string references,
/// both of which live or die by relocation.
static OPS: [(&str, Op); 2] = [("double", double), ("square", square)];

fn double(x: u32) -> u32 {
    x * 2
}

fn square(x: u32) -> u32 {
    x * x
}

// The loader passes a table it owns and keeps alive for the
// program's life; that is the entry point's contract, and the
// pointer is checked below before anything is read through it.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn app_main(raw: *const ThyraApi) -> i32 {
    // SAFETY: the loader passes the kernel's live table.
    let Ok(api) = (unsafe { Api::from_raw(raw) }) else {
        // A kernel too old to run this: the one failure it can report
        // before it has anything to report with.
        return 1;
    };
    api.print(GREETING);

    let mut ok = true;
    ok &= NUMBERS.iter().sum::<u32>() == 100;
    ok &= OPS[0].0 == "double" && (OPS[0].1)(21) == 42;
    ok &= OPS[1].0 == "square" && (OPS[1].1)(7) == 49;
    ok &= RUNS.fetch_add(1, Ordering::AcqRel) == 0; // fresh bss per load

    let t0 = api.ticks();
    api.sleep_ms(20);
    ok &= api.ticks().wrapping_sub(t0) >= 2;

    if let Ok(sem) = api.sem_create(0) {
        let _ = sem.release();
        ok &= sem.acquire().is_ok();
        let _ = sem.destroy();
    } else {
        ok = false;
    }

    api.print(if ok {
        "app(hello): statics, fn tables, timing, api: PASS\n"
    } else {
        "app(hello): FAIL\n"
    });

    // Proof that a program is given what followed its name.
    let mut argbuf = [0u8; 64];
    let args = api.args(&mut argbuf);
    if !args.is_empty() {
        api.print("app(hello): args '");
        api.print(args);
        api.print("'\n");
    }

    // Then stay resident: blink a board LED if there is one (LD7 on
    // the DISCO), otherwise just idle. `kill <id>` ends the task and
    // the loader reclaims the memory on the next load.
    let has_led = api.led_set(LED_INDEX, true).is_ok();
    api.print(if has_led {
        "app(hello): staying resident, blinking LED 1. `kill <id>` stops it\n"
    } else {
        "app(hello): staying resident, no LED to blink. `kill <id>` stops it\n"
    });
    let mut on = false;
    loop {
        on = !on;
        if has_led {
            let _ = api.led_set(LED_INDEX, on);
        }
        api.sleep_ms(250);
    }
}

/// Silkscreen index 1 = LD7 (green) on the DISCO.
const LED_INDEX: u32 = 1;

/// Marks this app as a background service: the shell starts it
/// without holding the console (no `&` needed, `kill` stops it).
#[no_mangle]
#[used]
pub static THYRA_DAEMON: u8 = 1;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
