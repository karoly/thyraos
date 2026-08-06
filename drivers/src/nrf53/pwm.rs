//! PWM for the nRF5340 application core, shaped for the job it has
//! today: driving an RGB LED. The peripheral plays duty cycles out of
//! RAM (EasyDMA); one four-slot sequence holds the three colors, the
//! fourth channel stays disconnected. 1 kHz carrier: PCLK16M through
//! the divide-by-16 prescaler, counter top 1000, so duties are per
//! mille of full brightness.

use core::ptr::write_volatile;

use thyra_hal::dt::PinRef;

const PWM0: usize = 0x5002_1000;

const TASKS_SEQSTART0: usize = PWM0 + 0x008;
const SHORTS: usize = PWM0 + 0x200;
const ENABLE: usize = PWM0 + 0x500;
const MODE: usize = PWM0 + 0x504;
const COUNTERTOP: usize = PWM0 + 0x508;
const PRESCALER: usize = PWM0 + 0x50C;
const DECODER: usize = PWM0 + 0x510;
const LOOP: usize = PWM0 + 0x514;
const SEQ0_PTR: usize = PWM0 + 0x520;
const SEQ0_CNT: usize = PWM0 + 0x524;
const SEQ0_REFRESH: usize = PWM0 + 0x528;
const SEQ0_ENDDELAY: usize = PWM0 + 0x52C;
const PSEL_OUT0: usize = PWM0 + 0x560;

pub const TOP: u16 = 1000;
/// Extra carrier periods each played value is held. The carrier is
/// 1 kHz (1 ms per period), so this is roughly the hold time in ms.
/// It must stay UNDER the caller's update interval: a fresh SEQSTART
/// arriving while the previous sequence is still playing is dropped,
/// which freezes the colour. Callers update ~every 20 ms, so 18
/// periods (~19 ms) drives the pins almost continuously yet always
/// finishes in time to latch the next colour.
const REFRESH_PERIODS: u32 = 18;

/// The sequence EasyDMA plays from; must live in RAM for the
/// peripheral to reach it. Bit 15 of each entry selects polarity.
static mut DUTIES: [u16; 4] = [0; 4];

/// The RGB LED on PWM0. One instance; taking it twice is a logic bug
/// (last configuration wins), same contract as the GPIO layer.
pub struct Rgb(());

impl Rgb {
    /// Route the three pins to PWM0 channels 0..2 and start the
    /// carrier at zero duty (dark).
    pub fn new(r: PinRef, g: PinRef, b: PinRef) -> Rgb {
        unsafe {
            for (i, p) in [r, g, b].iter().enumerate() {
                write_volatile(
                    (PSEL_OUT0 + 4 * i) as *mut u32,
                    (p.port as u32) << 5 | p.pin as u32,
                );
            }
            write_volatile((PSEL_OUT0 + 12) as *mut u32, 1 << 31); // ch3 disconnected
            write_volatile(MODE as *mut u32, 0); // count up
            write_volatile(PRESCALER as *mut u32, 4); // 16 MHz / 16
            write_volatile(COUNTERTOP as *mut u32, TOP as u32);
            write_volatile(DECODER as *mut u32, 2); // one value per channel
            write_volatile(LOOP as *mut u32, 0);
            write_volatile(SHORTS as *mut u32, 0);
            write_volatile(SEQ0_PTR as *mut u32, core::ptr::addr_of!(DUTIES) as u32);
            write_volatile(SEQ0_CNT as *mut u32, 4);
            // Hold each played value for many carrier periods so one
            // SEQSTART fills the whole gap until the next update: the
            // pins drive continuously (bright, steady color) instead
            // of the single 1 ms pulse a REFRESH of 0 gave, which left
            // the LED dark ~19/20 of the time and looking stuck.
            write_volatile(SEQ0_REFRESH as *mut u32, REFRESH_PERIODS);
            write_volatile(SEQ0_ENDDELAY as *mut u32, 0);
            write_volatile(ENABLE as *mut u32, 1);
        }
        let mut rgb = Rgb(());
        rgb.set(0, 0, 0);
        rgb
    }

    /// Brightness per channel in per mille (0..=1000). The polarity
    /// bit makes the compare value "time high", matching the
    /// active-high LED: verified on the glass, not the datasheet.
    pub fn set(&mut self, r: u16, g: u16, b: u16) {
        unsafe {
            let d = core::ptr::addr_of_mut!(DUTIES) as *mut u16;
            write_volatile(d, 0x8000 | r.min(TOP));
            write_volatile(d.add(1), 0x8000 | g.min(TOP));
            write_volatile(d.add(2), 0x8000 | b.min(TOP));
            write_volatile(d.add(3), 0x8000);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            // Play the fresh duties; REFRESH keeps them on until the
            // next call, so the colour is steady between updates.
            write_volatile(TASKS_SEQSTART0 as *mut u32, 1);
        }
    }
}
