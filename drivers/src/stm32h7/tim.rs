//! General-purpose timers: a free-running 32-bit microsecond timebase
//! (TIM2) and periodic callbacks (TIM3 via `kernel::irq`).

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const TIM2: usize = 0x4000_0000;
const TIM3: usize = 0x4000_0400;

const CR1: usize = 0x00;
const DIER: usize = 0x0C;
const SR: usize = 0x10;
const CNT: usize = 0x24;
const PSC: usize = 0x28;
const ARR: usize = 0x2C;

const CR1_CEN: u32 = 1;
const DIER_UIE: u32 = 1;
const TIM3_IRQ: usize = 29;

/// APB1 timer kernel clock after the 400 MHz bring-up: 2 × pclk1.
const TIMCLK_HZ: u32 = 200_000_000;

/// Start TIM2 as a free-running 1 MHz, 32-bit counter (wraps every ~71 min;
/// use wrapping subtraction for intervals).
pub fn micros_init() {
    rcc::enable(rcc::APB1LENR, 0); // TIM2EN
    unsafe {
        write_volatile((TIM2 + PSC) as *mut u32, TIMCLK_HZ / 1_000_000 - 1);
        write_volatile((TIM2 + ARR) as *mut u32, u32::MAX);
        write_volatile((TIM2 + 0x14) as *mut u32, 1); // EGR.UG: latch PSC
        write_volatile((TIM2 + CR1) as *mut u32, CR1_CEN);
    }
}

/// Microseconds since `micros_init` (32-bit, wrapping).
pub fn micros() -> u32 {
    unsafe { read_volatile((TIM2 + CNT) as *const u32) }
}

/// Run `handler` every `hz` times per second from TIM3's update interrupt
/// (interrupt context — keep it short).
pub fn periodic(hz: u32, handler: fn()) {
    use core::sync::atomic::{AtomicUsize, Ordering};
    static HANDLER: AtomicUsize = AtomicUsize::new(0);
    HANDLER.store(handler as usize, Ordering::Release);

    fn isr() {
        unsafe { write_volatile((TIM3 + SR) as *mut u32, 0) }; // clear UIF
        let raw = HANDLER.load(Ordering::Acquire);
        if raw != 0 {
            // SAFETY: stored from a valid `fn()` above.
            let f: fn() = unsafe { core::mem::transmute(raw) };
            f();
        }
    }

    rcc::enable(rcc::APB1LENR, 1); // TIM3EN
    unsafe {
        // 10 kHz base tick, ARR sets the callback rate.
        write_volatile((TIM3 + PSC) as *mut u32, TIMCLK_HZ / 10_000 - 1);
        write_volatile((TIM3 + ARR) as *mut u32, (10_000 / hz.max(1)).max(1) - 1);
        write_volatile((TIM3 + 0x14) as *mut u32, 1); // EGR.UG
        write_volatile((TIM3 + SR) as *mut u32, 0);
        write_volatile((TIM3 + DIER) as *mut u32, DIER_UIE);
        write_volatile((TIM3 + CR1) as *mut u32, CR1_CEN);
    }
    thyra_kernel::irq::register(TIM3_IRQ, isr);
}
