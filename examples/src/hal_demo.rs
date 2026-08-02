//! HAL + device-tree demo on the STM32H745I-DISCO's own hardware:
//!
//! - **blinky**: LD1 (green) toggles at 2 Hz via `Periodic` and the GPIO
//!   driver — the pin comes from the board crate, not a magic number.
//! - **button**: B1 (blue) fires an EXTI edge interrupt whose handler
//!   releases a `Semaphore`; a task blocks on it, toggles LD2 (red) and
//!   prints the press count. Zero polling anywhere.
//! - **rng**: prints four true-random words from the hardware TRNG.
//!
//! On QEMU targets the tasks aren't spawned (no STM32 hardware) — the
//! example prints a note instead.

use thyra_kernel::prelude::*;

#[cfg(feature = "stm32h7-bench")]
mod hw {
    use super::*;
    use board_current as board;
    use thyra_hal::Rng as _;

    #[task(prio = 2, stack = 4096, on = core(0))]
    pub fn blinky() {
        // Singleton take: a second claimant would get None, not a conflict.
        let mut led = board::take_led_green().unwrap();
        let mut every = Periodic::every_ms(250);
        loop {
            every.wait();
            led.toggle();
        }
    }

    #[task(prio = 2, stack = 8192, on = core(0))]
    pub fn button() {
        // `bind` wired EXTI → NVIC → semaphore; `wait_press` is all that
        // remains visible. Zero polling, zero ISR code in the app.
        let btn = board::take_user_button().unwrap();
        let mut red = board::take_led_red().unwrap();
        let mut count = 0u32;
        kprintln!("[button] press the blue USER button!");
        loop {
            btn.wait_press();
            count += 1;
            red.toggle();
            kprintln!(
                "[button] press #{count} ({})",
                if btn.is_pressed() { "held" } else { "released" }
            );
        }
    }

    #[task(prio = 3, stack = 4096, on = core(0))]
    pub fn rng() {
        let mut rng = thyra_drivers::stm32h7::rng::Rng::new();
        kprint!("[rng] true randomness:");
        for _ in 0..4 {
            kprint!(" {:08x}", rng.next_u32());
        }
        kprintln!("");
    }
}

#[cfg(feature = "xmc4-bench")]
mod xmc_hw {
    use super::*;
    use board_current as board;

    #[task(prio = 2, stack = 4096, on = core(0))]
    pub fn blinky() {
        let mut led = board::take_led_green().unwrap();
        let mut every = Periodic::every_ms(250);
        loop {
            every.wait();
            led.toggle();
        }
    }

    #[task(prio = 2, stack = 8192, on = core(0))]
    pub fn button() {
        let btn = board::take_user_button().unwrap();
        let mut led = board::take_led_red().unwrap();
        let mut count = 0u32;
        kprintln!("[button] press the USER button (BUTTON1)");
        loop {
            btn.wait_press(); // polled at tick rate (ERU upgrade pending)
            count += 1;
            led.toggle();
            kprintln!("[button] press #{count}");
        }
    }
}

#[cfg(not(any(feature = "stm32h7-bench", feature = "xmc4-bench")))]
#[task(prio = 2, stack = 4096)]
fn hal_demo_note() {
    kprintln!("hal demo: drives STM32H745I-DISCO LEDs/button/RNG — run it on the board");
}
