//! Timers: a free-running 32-bit microsecond timebase (TIM2), periodic
//! callbacks (TIM3 via `kernel::irq`), and PWM output (TIM1).

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const TIM1: usize = 0x4001_0000;
const TIM2: usize = 0x4000_0000;
const TIM3: usize = 0x4000_0400;

const CR1: usize = 0x00;
const DIER: usize = 0x0C;
const SR: usize = 0x10;
const EGR: usize = 0x14;
const CCMR1: usize = 0x18;
const CCMR2: usize = 0x1C;
const CCER: usize = 0x20;
const CNT: usize = 0x24;
const PSC: usize = 0x28;
const ARR: usize = 0x2C;
const CCR1: usize = 0x34;
const BDTR: usize = 0x44;

const CR1_CEN: u32 = 1;
const CR1_ARPE: u32 = 1 << 7;
const DIER_UIE: u32 = 1;
const BDTR_MOE: u32 = 1 << 15;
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
/// (interrupt context, so keep it short).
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

/// PWM on an output channel of TIM1 (advanced-control, so outputs need
/// the master enable in BDTR). The caller routes the pin; TIM1 outputs
/// are AF1 (PA8 = CH1, the DISCO's Arduino D5).
pub struct Pwm {
    base: usize,
    ch: u8,
    period: u32,
}

impl Pwm {
    /// TIM1 channel `ch` (1..=4) at `freq_hz`, starting at 0 % duty.
    pub fn tim1(ch: u8, freq_hz: u32) -> Pwm {
        assert!((1..=4).contains(&ch));
        rcc::enable(rcc::APB2ENR, 0); // TIM1EN
        let period = (1_000_000 / freq_hz.max(1)).max(2);
        unsafe {
            // 1 MHz counting; PWM mode 1 with preloaded compare.
            write_volatile((TIM1 + PSC) as *mut u32, TIMCLK_HZ / 1_000_000 - 1);
            write_volatile((TIM1 + ARR) as *mut u32, period - 1);
            // OCxM = 0b110 (PWM mode 1) + OCxPE, two channels per CCMR.
            let ccmr = TIM1 + if ch <= 2 { CCMR1 } else { CCMR2 };
            let shift = (((ch - 1) % 2) as u32) * 8;
            let v = read_volatile(ccmr as *const u32) & !(0xFF << shift);
            write_volatile(ccmr as *mut u32, v | ((0b0110_1000) << shift));
            // Enable the output; polarity active-high (reset default).
            let ccer = TIM1 + CCER;
            let en = 1 << ((ch as u32 - 1) * 4);
            write_volatile(ccer as *mut u32, read_volatile(ccer as *const u32) | en);
            write_volatile((TIM1 + BDTR) as *mut u32, BDTR_MOE);
            write_volatile((TIM1 + CCR1 + 4 * (ch as usize - 1)) as *mut u32, 0);
            write_volatile((TIM1 + EGR) as *mut u32, 1); // UG: latch PSC/ARR
            write_volatile((TIM1 + CR1) as *mut u32, CR1_ARPE | CR1_CEN);
        }
        Pwm { base: TIM1, ch, period }
    }

    /// Duty cycle in per-mille (0..=1000).
    pub fn set_duty_permille(&mut self, pm: u32) {
        let ccr = self.base + CCR1 + 4 * (self.ch as usize - 1);
        unsafe { write_volatile(ccr as *mut u32, self.period * pm.min(1000) / 1000) };
    }
}
