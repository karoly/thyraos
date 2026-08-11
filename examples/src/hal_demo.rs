//! HAL + device-tree demo on the STM32H745I-DISCO's own hardware:
//!
//! - **blinky**: the board's first user LED toggles at 2 Hz via
//!   `Periodic`. The pin comes from the board data, and the LED is
//!   addressed by silkscreen index, not by colour.
//! - **button**: the first user button wakes a task (EXTI edge interrupt
//!   → `Semaphore` on the DISCO; polled on the XMC until an ERU driver
//!   lands), which toggles the second LED and prints a press count.
//! - **rng**: prints four true-random words from the hardware TRNG.
//!
//! On QEMU targets the tasks aren't spawned, because there is no STM32
//! hardware, and the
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
        let mut led = board::take_led(0).unwrap(); // first silkscreen LED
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
        let btn = board::take_button(0).unwrap();
        let mut other = board::take_led(1).unwrap();
        let mut count = 0u32;
        kprintln!("[button] press {}: it toggles {}", board::BUTTON_NAMES[0], board::LED_NAMES[1]);
        loop {
            btn.wait_press();
            count += 1;
            other.toggle();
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
            match rng.next_u32() {
                Some(v) => kprint!(" {v:08x}"),
                None => {
                    kprint!(" (generator fault)");
                    break;
                }
            }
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
        let mut led = board::take_led(0).unwrap(); // first silkscreen LED
        let mut every = Periodic::every_ms(250);
        loop {
            every.wait();
            led.toggle();
        }
    }

    #[task(prio = 2, stack = 8192, on = core(0))]
    pub fn button() {
        let btn = board::take_button(0).unwrap();
        let mut other = board::take_led(1).unwrap();
        let mut count = 0u32;
        kprintln!("[button] press {}: it toggles {}", board::BUTTON_NAMES[0], board::LED_NAMES[1]);
        loop {
            btn.wait_press(); // polled at tick rate (ERU upgrade pending)
            count += 1;
            other.toggle();
            kprintln!("[button] press #{count}");
        }
    }
}

#[cfg(not(any(feature = "stm32h7-bench", feature = "xmc4-bench")))]
#[task(prio = 2, stack = 4096)]
fn hal_demo_note() {
    kprintln!("hal demo: drives STM32H745I-DISCO LEDs/button/RNG; run it on the board");
}
