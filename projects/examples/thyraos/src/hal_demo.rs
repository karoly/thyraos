//! HAL + device-tree demo on the STM32H745I-DISCO's own hardware:
//!
//! - **blinky** (DISCO): the board's first user LED toggles at 2 Hz via
//!   `Periodic`. The pin comes from the board data, and the LED is
//!   addressed by silkscreen index, not by colour.
//! - **breathe** (XMC4700): the same LED, but pulsing the way a
//!   sleeping laptop does, driven by a CCU8 slice rather than by the
//!   CPU toggling the pin. It replaced that board's blinky rather than
//!   joining it: both wanted LED1, and a GPIO fighting a timer for one
//!   pad looks like a driver bug from across the room.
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
    use thyra_drivers::xmc4::{ccu8, gpio};

    /// A demo you cannot `ls /dev` from is a poor demo. Nothing here
    /// calls the platform, so without this the linker leaves its
    /// object (and with it `/dev`, `cat`, `mount` and the net
    /// commands) out of the image; referencing one symbol keeps it.
    #[used]
    static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

    /// LED1 breathing, the way a sleeping laptop does it, driven by
    /// CCU8 rather than by the CPU toggling a pin.
    ///
    /// Two curves stacked, because either alone looks wrong. The
    /// smoothstep flattens both ends of the ramp so the light does not
    /// visibly stop and turn around at the extremes, and squaring its
    /// output undoes the eye's response, which is roughly logarithmic:
    /// without that the LED spends most of the cycle looking equally
    /// bright and then drops off a cliff near zero.
    // 3 KiB against a measured high-water mark of 1204 bytes. This
    // board's RAM is tight enough that the platform only fits in the
    // demo image if the demo's own tasks are sized to what they use,
    // and this one formats a line at startup on top of its loop.
    #[task(prio = 2, stack = 3072, on = core(0))]
    pub fn breathe() {
        // Claimed even though the pin is handed to the timer a moment
        // later: the singleton is what stops something else deciding
        // it also owns LED1, which is exactly the collision this task
        // replaces.
        let _led = board::take_led(0).unwrap();

        // The clock calibration finishes a couple of seconds into the
        // boot and reads 0 until it does; a zero clock makes every PWM
        // period come out zero. Wait for it, then fall back to the
        // tree's documented figure rather than never starting.
        let mut hz = 0;
        for _ in 0..50 {
            hz = thyra_kernel::measure_cpu_hz();
            if hz != 0 {
                break;
            }
            sched::sleep_ms(100);
        }
        let period = ccu8::pwm_up(
            board::PWM_LED_SLICE as usize,
            if hz != 0 { hz } else { board::PERIPH_HZ },
            // 2.5 kHz, which is a compromise between two limits that
            // pull in opposite directions.
            //
            // One count has to be a pulse the pin can make, so the
            // slice clock is held near 9 MHz (111 ns a count). A
            // period then has f_slice / f_pwm counts, so a *higher*
            // carrier buys fewer brightness steps: at 20 kHz there are
            // only 450, the smallest non-zero duty is 0.22 %, and
            // because perceived brightness goes roughly as the 1/2.2
            // power of duty, that first step is already about 8 % of
            // full brightness. The fade then sits at exactly zero for
            // a quarter of a second and pops on, which is what reads
            // as blinking at the dark end.
            //
            // At 2.5 kHz there are 3600 steps, the smallest is 0.028 %
            // duty, and the first visible step is around 3 % of
            // perceived brightness. Still far above flicker fusion for
            // a light that holds still.
            2_500,
        );
        if period == 0 {
            kprintln!("[breathe] no PWM period fits this clock; LED1 left alone");
            return;
        }
        let pin = board::LED_NODES[0].pin.af(board::PWM_LED_AF as u8);
        gpio::Pin::from_ref(pin).set_mode(gpio::Mode::Alt(board::PWM_LED_AF as u8));
        // Measured off the pad, not computed: the carrier is the one
        // number here that has to be above what an eye can see, and a
        // period in counts says nothing about that on its own.
        ccu8::duty(board::PWM_LED_SLICE as usize, period, period / 2);
        let probe = gpio::Pin::from_ref(board::LED_NODES[0].pin);
        let (mut edges, mut last) = (0u32, probe.level());
        let start = thyra_kernel::timer::ticks();
        while thyra_kernel::timer::ticks().wrapping_sub(start) < 10 {
            let now = probe.level();
            if now != last {
                edges += 1;
                last = now;
            }
        }
        kprintln!(
            "[breathe] {} pulsing from CCU80 slice {}, {} counts a period, carrier {} Hz",
            board::LED_NAMES[0],
            board::PWM_LED_SLICE,
            period,
            edges * 10 / 2, // two edges a period, over 100 ms
        );

        // 250 steps each way at 8 ms: still a four second cycle, but
        // quantised four times as finely. A hundred steps is about one
        // per cent of the perceptual range each, close enough to the
        // eye's discrimination threshold to read as stepping rather
        // than motion, and it was seen as jumps from the board.
        const HALF: u32 = 250;
        // In 1/65536 rather than per cent. At the dark end the duty is
        // a handful of counts and the eye judges brightness by ratio,
        // so 0 -> 7 -> 21 counts reads as three jumps rather than a
        // fade: the arithmetic needs its resolution exactly where the
        // numbers are smallest, which per-cent scaling does not have.
        const ONE: u64 = 65_536;
        let mut step = 0u32;
        let mut rising = true;
        let mut every = Periodic::every_ms(8);
        loop {
            every.wait();
            let x = step as u64 * ONE / HALF as u64; // 0..ONE
            // smoothstep: 3x^2 - 2x^3, flat at both ends so the light
            // does not visibly stop and turn around.
            let s = (3 * x * x / ONE).saturating_sub(2 * x * x / ONE * x / ONE);
            // and gamma, undoing the eye's roughly logarithmic response.
            let level = s * s / ONE;
            ccu8::duty(
                board::PWM_LED_SLICE as usize,
                period,
                (period as u64 * level / ONE) as u16,
            );

            if rising {
                step += 1;
                if step == HALF {
                    rising = false;
                }
            } else {
                step -= 1;
                if step == 0 {
                    rising = true;
                }
            }
        }
    }

    // 4 KiB against a measured 884; see `breathe`.
    #[task(prio = 2, stack = 4096, on = core(0))]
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

#[cfg(feature = "lpc55-bench")]
mod lpc_hw {
    use super::*;
    use board_current as board;
    use thyra_drivers::lpc55::{ctimer, iocon};

    /// Keeps the platform (and with it `/dev`) linked into the image;
    /// see the XMC module above for why.
    #[used]
    static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

    /// The first LED breathing, the way a sleeping laptop does it,
    /// from CTIMER2's match output on the LED's own pad. The curve is
    /// the XMC's: smoothstep so the light never visibly stops at the
    /// ends, squared to undo the eye's roughly logarithmic response.
    #[task(prio = 2, stack = 3072, on = core(0))]
    pub fn breathe() {
        // The singleton, so nothing else decides it owns this LED.
        let _led = board::take_led(0).unwrap();
        let hz = thyra_kernel::measure_cpu_hz();
        let hz = if hz != 0 { hz } else { board::CPU_HZ };
        let (timer, channel) = (board::PWM_LED_CTIMER as usize, board::PWM_LED_MATCH as usize);
        // 2.5 kHz: 60000 counts a period from 150 MHz, far finer than
        // the eye, and a carrier no eye can see.
        let period = ctimer::pwm_up(timer, channel, hz, 2_500);
        if period == 0 {
            kprintln!("[breathe] no PWM period fits this clock; {} left alone", board::LED_NAMES[0]);
            return;
        }
        let pin = board::LED_NODES[0].pin;
        iocon::function(pin.port, pin.pin, board::PWM_LED_AF as u8);
        kprintln!(
            "[breathe] {} pulsing from CTIMER{timer} match {channel}, {period} counts a period at {} Hz",
            board::LED_NAMES[0],
            hz / period
        );

        const HALF: u32 = 250;
        const ONE: u64 = 65_536;
        let mut step = 0u32;
        let mut rising = true;
        let mut every = Periodic::every_ms(8);
        loop {
            every.wait();
            let x = step as u64 * ONE / HALF as u64;
            let s = (3 * x * x / ONE).saturating_sub(2 * x * x / ONE * x / ONE);
            let level = s * s / ONE;
            ctimer::pwm_duty(timer, channel, (period as u64 * level / ONE) as u32);
            if rising {
                step += 1;
                if step == HALF {
                    rising = false;
                }
            } else {
                step -= 1;
                if step == 0 {
                    rising = true;
                }
            }
        }
    }

    /// A press of the first button toggles the second LED, the task
    /// parked on a PINT channel in between.
    #[task(prio = 2, stack = 4096, on = core(0))]
    pub fn button() {
        let btn = board::take_button(0).unwrap();
        let mut other = board::take_led(1).unwrap();
        let mut count = 0u32;
        kprintln!("[button] press {}: it toggles {}", board::BUTTON_NAMES[0], board::LED_NAMES[1]);
        loop {
            btn.wait_press();
            count += 1;
            other.toggle();
            kprintln!("[button] press #{count}");
        }
    }
}

#[cfg(feature = "mcxn-bench")]
mod mcxn_hw {
    use super::*;
    use board_current as board;
    use thyra_drivers::mcxn::{ctimer, port};

    /// Keeps the platform (and with it `/dev`) linked into the image;
    /// see the XMC module above for why.
    #[used]
    static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

    /// The first LED breathing, the way a sleeping laptop does it,
    /// from CTIMER2's match output on the LED's own pad. The curve is
    /// the XMC's: smoothstep so the light never visibly stops at the
    /// ends, squared to undo the eye's roughly logarithmic response.
    #[task(prio = 2, stack = 3072, on = core(0))]
    pub fn breathe() {
        // The singleton, so nothing else decides it owns this LED.
        let _led = board::take_led(0).unwrap();
        let hz = thyra_drivers::mcxn::syscon::FRO_HF_48M_HZ;
        let (timer, channel) = (board::PWM_LED_CTIMER as usize, board::PWM_LED_MATCH as usize);
        // 2.5 kHz: 19200 counts a period from FRO_HF, far finer than
        // the eye, and a carrier no eye can see.
        let period = ctimer::pwm_up(timer, channel, 2_500);
        if period == 0 {
            kprintln!("[breathe] no PWM period fits this clock; {} left alone", board::LED_NAMES[0]);
            return;
        }
        let pin = board::LED_NODES[0].pin;
        port::function(pin.port, pin.pin, board::PWM_LED_AF as u8);
        kprintln!(
            "[breathe] {} pulsing from CTIMER{timer} match {channel}, {period} counts a period at {} Hz",
            board::LED_NAMES[0],
            hz / period
        );

        const HALF: u32 = 250;
        const ONE: u64 = 65_536;
        let mut step = 0u32;
        let mut rising = true;
        let mut every = Periodic::every_ms(8);
        loop {
            every.wait();
            let x = step as u64 * ONE / HALF as u64;
            let s = (3 * x * x / ONE).saturating_sub(2 * x * x / ONE * x / ONE);
            let level = s * s / ONE;
            ctimer::pwm_duty(timer, channel, (period as u64 * level / ONE) as u32);
            if rising {
                step += 1;
                if step == HALF {
                    rising = false;
                }
            } else {
                step -= 1;
                if step == 0 {
                    rising = true;
                }
            }
        }
    }

    /// A press of the first button toggles the second LED, the task
    /// parked on a PINT channel in between.
    #[task(prio = 2, stack = 4096, on = core(0))]
    pub fn button() {
        let btn = board::take_button(0).unwrap();
        let mut other = board::take_led(1).unwrap();
        let mut count = 0u32;
        kprintln!("[button] press {}: it toggles {}", board::BUTTON_NAMES[0], board::LED_NAMES[1]);
        loop {
            btn.wait_press();
            count += 1;
            other.toggle();
            kprintln!("[button] press #{count}");
        }
    }
}

#[cfg(not(any(feature = "stm32h7-bench", feature = "xmc4-bench", feature = "lpc55-bench", feature = "mcxn-bench")))]
#[task(prio = 2, stack = 4096)]
fn hal_demo_note() {
    kprintln!("hal demo: drives STM32H745I-DISCO LEDs/button/RNG; run it on the board");
}
