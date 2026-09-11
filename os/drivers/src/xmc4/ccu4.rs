//! CCU4 timers: a free-running microsecond timebase on CCU40 slice 0.
//!
//! Each CCU4 module has four 16-bit slices; slice 0 is run as a
//! free-running counter. The counter is 16-bit, so [`micros`] extends
//! it to 32 bits in software by accumulating wraps: call it more often
//! than every 65 ms.
//!
//! The prescaler only divides by powers of two, so a tick is never
//! exactly a microsecond: from this board's 144 MHz the closest rates
//! are 1.125 MHz and 562.5 kHz. The rate is chosen at or above 1 MHz
//! to keep resolution, and [`micros`] scales ticks into real
//! microseconds rather than pretending one tick is one.
//!
//! It used to pretend. The selection loop stopped at the first rate at
//! or *below* 1 MHz, which is 562.5 kHz here, so every microsecond
//! this returned was 1.78 real ones and every measurement quoted in
//! them, on every board bench, was 44 % short. Nothing caught it
//! because nothing compared the timebase against another clock; `cat
//! /dev/timer0` does now.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use super::scu;

/// SCU_CLK.CLKSET / CLKSTAT: the CCU *clock domain* enable, which sits
/// above the per-peripheral gate: without CCUCEN the module is
/// addressable but unclocked, so every register reads back 0.
const SCU_CLKSET: usize = 0x5000_4604;
const SCU_CLKSTAT: usize = 0x5000_4600;
const CCUCEN: u32 = 1 << 4;

const CCU40: usize = 0x4000_C000;
const GCTRL: usize = CCU40 + 0x00;
const GIDLC: usize = CCU40 + 0x0C; // clear slice idle (starts its clock)
const GCSS: usize = CCU40 + 0x10; // shadow-transfer request

const CC40: usize = 0x4000_C100;
const TCSET: usize = CC40 + 0x0C;
const TC: usize = CC40 + 0x14;
const PSL: usize = CC40 + 0x18;
const PSC: usize = CC40 + 0x24; // prescaler (fCCU >> PSC)
const PRS: usize = CC40 + 0x34; // shadow period
const TIMER: usize = CC40 + 0x70;

static LAST: AtomicU32 = AtomicU32::new(0);
static HIGH: AtomicU32 = AtomicU32::new(0);
/// The slice's actual tick rate, from the prescaler `micros_init`
/// picked. Zero until then, which makes [`micros`] return raw ticks
/// rather than divide by it.
static TICK_HZ: AtomicU32 = AtomicU32::new(0);

/// Start the 1 MHz timebase. `module_clock_hz` is the CCU clock (fCCU).
pub fn micros_init(module_clock_hz: u32) {
    scu::enable(scu::PERIPH_CCU40);
    unsafe {
        // Enable the CCU clock domain and wait for it.
        write_volatile(SCU_CLKSET as *mut u32, CCUCEN);
        for _ in 0..100_000 {
            if read_volatile(SCU_CLKSTAT as *const u32) & CCUCEN != 0 {
                break;
            }
        }
        let psc = psc_used(module_clock_hz);
        write_volatile(GCTRL as *mut u32, 0); // module clock = fCCU, no suspend
        // CS0I: slice 0 out of idle; SPRB: start the module prescaler;
        // without the prescaler running the slice gets no clock and TIMER
        // stays at 0; PSIC clears the prescaler first.
        write_volatile(GIDLC as *mut u32, (1 << 0) | (1 << 8) | (1 << 9));
        write_volatile((CC40 + 0x00) as *mut u32, 0); // INS: no external inputs
        write_volatile(TC as *mut u32, 0); // edge-aligned, continuous count
        write_volatile(PSL as *mut u32, 0);
        write_volatile(PSC as *mut u32, psc);
        write_volatile(PRS as *mut u32, 0xFFFF); // free-running period
        write_volatile(GCSS as *mut u32, 1 << 0); // commit slice-0 shadows
        write_volatile(TCSET as *mut u32, 1); // run slice 0
    }
    LAST.store(0, Ordering::Relaxed);
    HIGH.store(0, Ordering::Relaxed);
    TICK_HZ.store(module_clock_hz >> psc_used(module_clock_hz), Ordering::Relaxed);
}

/// The prescaler exponent to use: the fastest setting that still
/// leaves the tick at or above 1 MHz, so a tick is never longer than a
/// microsecond and [`micros`] only ever divides. One function, so the
/// rate stored and the rate programmed cannot drift apart.
fn psc_used(module_clock_hz: u32) -> u32 {
    let mut psc = 0u32;
    while psc < 15 && (module_clock_hz >> (psc + 1)) >= 1_000_000 {
        psc += 1;
    }
    psc
}

/// Microseconds since [`micros_init`], extended to 32 bits in
/// software. NOT safe to call concurrently: the swap-then-conditional-
/// increment is three separate atomics, so two racing callers around a
/// 16-bit wrap can double-count or read a torn extension (a 65 ms
/// jump). Today's callers are single-threaded shell commands; a timer
/// service shared across threads would need a lock or a 32-bit-capture
/// scheme.
pub fn micros() -> u32 {
    let now = (unsafe { read_volatile(TIMER as *const u32) } & 0xFFFF) as u32;
    let last = thyra_kernel::rmw::swap_u32(&LAST, now, Ordering::Relaxed);
    if now < last {
        thyra_kernel::rmw::add_u32(&HIGH, 1, Ordering::Relaxed);
    }
    let ticks = (HIGH.load(Ordering::Relaxed) << 16) | now;
    match TICK_HZ.load(Ordering::Relaxed) {
        0 => ticks, // not started; raw ticks are the best on offer
        hz => ((ticks as u64 * 1_000_000) / hz as u64) as u32,
    }
}
