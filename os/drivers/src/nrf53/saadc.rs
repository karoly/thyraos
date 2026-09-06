//! SAADC one-shot sampling on the nRF5340 application core. Single
//! channel, single conversion, polled: the battery gauge needs one
//! 12-bit number every few seconds, so the scan/oversample machinery
//! and EasyDMA buffering stay at their simplest (a one-word result
//! buffer on the caller's stack).
//!
//! Offsets and field values from the product's register map: tasks at
//! +0x000.., events at +0x100.., ENABLE +0x500, channel 0 config
//! cluster at +0x510, RESOLUTION +0x5F0, RESULT EasyDMA at +0x62C.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::dt::MmioNode;

const TASKS_START: usize = 0x000;
const TASKS_SAMPLE: usize = 0x004;
const TASKS_STOP: usize = 0x008;
const TASKS_CALIBRATE: usize = 0x00C;
const EVENTS_STARTED: usize = 0x100;
const EVENTS_END: usize = 0x104;
const EVENTS_CALDONE: usize = 0x110;
const EVENTS_STOPPED: usize = 0x114;
const ENABLE: usize = 0x500;
const CH0_PSELP: usize = 0x510;
const CH0_PSELN: usize = 0x514;
const CH0_CONFIG: usize = 0x518;
const RESOLUTION: usize = 0x5F0;
const RESULT_PTR: usize = 0x62C;
const RESULT_MAXCNT: usize = 0x630;

/// Single-ended input, positive pin only: PSELP encodes AIN index + 1.
fn pselp(ain: u8) -> u32 {
    1 + ain as u32
}

pub struct Saadc {
    base: usize,
}

impl Saadc {
    fn w(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) };
    }
    fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }
    /// Bounded event wait: a misconfigured channel must surface as a
    /// stuck-at-zero reading, not hang the battery task forever.
    fn wait(&self, ev: usize) {
        for _ in 0..1_000_000 {
            if self.r(ev) != 0 {
                break;
            }
        }
        self.w(ev, 0);
    }

    /// Bring the ADC up and run its offset calibration once.
    pub fn up(node: &MmioNode) -> Saadc {
        let s = Saadc { base: node.base };
        s.w(ENABLE, 1);
        s.w(EVENTS_CALDONE, 0);
        s.w(TASKS_CALIBRATE, 1);
        s.wait(EVENTS_CALDONE);
        s
    }

    /// One single-ended conversion of `ain` in millivolts at the pin.
    /// Gain 1 against the internal 0.6 V reference (full scale
    /// 600 mV), the longest acquisition time because our source is a
    /// megohm-class divider.
    pub fn sample_mv(&self, ain: u8) -> u32 {
        self.w(CH0_PSELP, pselp(ain));
        self.w(CH0_PSELN, 0);
        // GAIN=1 (5<<8), REFSEL=internal (0<<12), TACQ=40 us (5<<16),
        // single-ended (0<<20), no burst.
        self.w(CH0_CONFIG, 5 << 8 | 5 << 16);
        self.w(RESOLUTION, 2); // 12 bit

        // EasyDMA writes this while the hardware runs: the binding is
        // mut and the pointer taken via addr_of_mut, or the write
        // happens behind a shared reference (UB in the abstract
        // machine even though the silicon does not care).
        let mut result: i16 = 0;
        self.w(RESULT_PTR, core::ptr::addr_of_mut!(result) as u32);
        self.w(RESULT_MAXCNT, 1);
        self.w(EVENTS_STARTED, 0);
        self.w(EVENTS_END, 0);
        self.w(TASKS_START, 1);
        self.wait(EVENTS_STARTED);
        self.w(TASKS_SAMPLE, 1);
        self.wait(EVENTS_END);
        self.w(EVENTS_STOPPED, 0);
        self.w(TASKS_STOP, 1);
        self.wait(EVENTS_STOPPED);

        // EasyDMA wrote the result behind the compiler's back.
        let raw = unsafe { read_volatile(core::ptr::addr_of!(result)) };
        let raw = raw.max(0) as u32; // offset noise can dip below zero
        raw * 600 / 4096
    }
}
