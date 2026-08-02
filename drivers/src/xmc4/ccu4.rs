//! CCU4 timers: a free-running microsecond timebase on CCU40 slice 0.
//!
//! Each CCU4 module has four 16-bit slices; slice 0 is run as a
//! free-running counter with the prescaler set so one tick is 1 µs. The
//! counter is 16-bit, so [`micros`] extends it to 32 bits in software by
//! accumulating wraps — call it more often than every 65 ms.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use super::scu;

const CCU40: usize = 0x4000_C000;
const GCTRL: usize = CCU40 + 0x00;
const GIDLC: usize = CCU40 + 0x0C;

const CC40: usize = 0x4000_C100;
const TCSET: usize = CC40 + 0x0C;
const TC: usize = CC40 + 0x14;
const PRS: usize = CC40 + 0x34;
const TIMER: usize = CC40 + 0x70;

static LAST: AtomicU32 = AtomicU32::new(0);
static HIGH: AtomicU32 = AtomicU32::new(0);

/// Start the 1 MHz timebase. `module_clock_hz` is the CCU clock (fCCU).
pub fn micros_init(module_clock_hz: u32) {
    scu::enable(scu::PERIPH_CCU40);
    unsafe {
        // Prescaler: fCCU / 2^PSC = 1 MHz (144 MHz → 2^7 = 128 → 1.125 MHz;
        // close enough for interval timing, exact for 128 MHz inputs).
        let mut psc = 0u32;
        while (module_clock_hz >> psc) > 1_000_000 && psc < 15 {
            psc += 1;
        }
        write_volatile(GCTRL as *mut u32, 0);
        write_volatile(GIDLC as *mut u32, 1 << 0); // clear slice-0 idle
        write_volatile(TC as *mut u32, 0); // edge-aligned, continuous
        write_volatile((CC40 + 0x00) as *mut u32, 0); // INS: no external inputs
        write_volatile(PRS as *mut u32, 0xFFFF); // free-running period
        write_volatile((CC40 + 0x18) as *mut u32, 0); // PSL
        write_volatile((CCU40 + 0x04) as *mut u32, psc << 0); // GCTRL prescaler? (PSC in slice)
        write_volatile((CC40 + 0x24) as *mut u32, psc); // FPCS/PSC value
        write_volatile((CCU40 + 0x08) as *mut u32, 1 << 0); // GCSS: transfer shadow
        write_volatile(TCSET as *mut u32, 1); // run slice 0
    }
    LAST.store(0, Ordering::Relaxed);
    HIGH.store(0, Ordering::Relaxed);
}

/// Microseconds since [`micros_init`], extended to 32 bits in software.
pub fn micros() -> u32 {
    let now = (unsafe { read_volatile(TIMER as *const u32) } & 0xFFFF) as u32;
    let last = LAST.swap(now, Ordering::Relaxed);
    if now < last {
        HIGH.fetch_add(1, Ordering::Relaxed);
    }
    (HIGH.load(Ordering::Relaxed) << 16) | now
}
