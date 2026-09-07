//! CPU clock measurement against the hibernate domain's 32.768 kHz
//! crystal (fitted on the Relax Kit). The XMC RTC has no subsecond
//! register, so unlike the STM32H7 version this cannot measure on
//! demand: [`calibrate`] busy-captures DWT cycle counts across one full
//! RTC second (run it once from a background boot task) and
//! [`measure_cpu_hz`] serves the cached result from then on.
//!
//! Hibernate-domain registers sit behind the SCU's serial mirror
//! interface: every write must wait for its MIRRSTS bit to clear first,
//! and reads return the automatically maintained mirror value.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

// SCU_POWER / SCU_RESET / SCU_HIBERNATE / SCU_GENERAL (XMC4700 CMSIS).
const PWRSTAT: usize = 0x5000_4200;
const PWRSET: usize = 0x5000_4204;
const RSTSTAT: usize = 0x5000_4400;
const RSTCLR: usize = 0x5000_4408;
const HDSTAT: usize = 0x5000_4300;
const HDCLR: usize = 0x5000_4304;
const HDCR: usize = 0x5000_430C;
const OSCULCTRL: usize = 0x5000_431C;
const MIRRSTS: usize = 0x5000_40C4;
const RTC_CTR: usize = 0x5000_4A04;
const RTC_TIM0: usize = 0x5000_4A20;

const HIB: u32 = 1 << 0; // PWRSET.HIB / PWRSTAT.HIBEN
const HIBRS: u32 = 1 << 9; // RSTSTAT / RSTCLR
const ULPWDG: u32 = 1 << 3; // HDSTAT / HDCLR / HDCR.ULPWDGEN
const RCS: u32 = 1 << 6; // HDCR: RTC clock = fULP
const STDBYSEL: u32 = 1 << 7; // HDCR: standby clock = fULP
const OSCUL_MODE: u32 = 0b11 << 4; // OSCULCTRL.MODE (0 = crystal enabled)
const MIRR_HDCLR: u32 = 1 << 1;
const MIRR_HDCR: u32 = 1 << 3;
const MIRR_OSCULCTRL: u32 = 1 << 7;
const MIRR_RTC_CTR: u32 = 1 << 8;

const DEMCR: usize = 0xE000_EDFC;
const DWT_CTRL: usize = 0xE000_1000;
const DWT_CYCCNT: usize = 0xE000_1004;

static MEASURED_HZ: AtomicU32 = AtomicU32::new(0);

fn r32(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
fn w32(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

/// Wait until the mirror interface has retired any pending write to the
/// register guarded by `mask` (transfers take a few 32 kHz cycles).
fn mirror_ready(mask: u32) -> bool {
    for _ in 0..100 {
        if r32(MIRRSTS) & mask == 0 {
            return true;
        }
        thyra_kernel::sched::sleep_ms(1);
    }
    false
}

fn seconds() -> u32 {
    r32(RTC_TIM0) & 0x3F
}

/// Power the hibernate domain, start the 32.768 kHz crystal, route it
/// to the RTC and start the RTC counting seconds.
fn hib_init() -> bool {
    if r32(PWRSTAT) & HIB == 0 {
        w32(PWRSET, HIB);
        for _ in 0..100 {
            if r32(PWRSTAT) & HIB != 0 {
                break;
            }
            thyra_kernel::sched::sleep_ms(1);
        }
        if r32(PWRSTAT) & HIB == 0 {
            return false;
        }
    }
    if r32(RSTSTAT) & HIBRS != 0 {
        w32(RSTCLR, HIBRS);
        thyra_kernel::sched::sleep_ms(1);
    }

    // Crystal mode (MODE = 0), then prove it oscillates: the OSC_ULP
    // watchdog flag only stays clear once the clock actually runs. A
    // 32 kHz crystal can take seconds to start.
    if r32(OSCULCTRL) & OSCUL_MODE != 0 {
        if !mirror_ready(MIRR_OSCULCTRL) {
            return false;
        }
        w32(OSCULCTRL, r32(OSCULCTRL) & !OSCUL_MODE);
    }
    if !mirror_ready(MIRR_HDCR) {
        return false;
    }
    w32(HDCR, r32(HDCR) | ULPWDG); // ULPWDGEN
    let mut alive = false;
    for _ in 0..500 {
        if !mirror_ready(MIRR_HDCLR) {
            return false;
        }
        w32(HDCLR, ULPWDG);
        thyra_kernel::sched::sleep_ms(10);
        if r32(HDSTAT) & ULPWDG == 0 {
            alive = true;
            break;
        }
    }
    if !alive {
        return false; // crystal never started (not fitted?)
    }

    // RTC and standby clock from the crystal; RTC divider 32768 → 1 Hz.
    if !mirror_ready(MIRR_HDCR) {
        return false;
    }
    w32(HDCR, r32(HDCR) | RCS | STDBYSEL);
    if !mirror_ready(MIRR_RTC_CTR) {
        return false;
    }
    w32(RTC_CTR, (0x7FFF << 16) | 1); // DIV, ENB
    true
}

/// Busy-capture the cycle counter at a seconds edge. Bounded; `None`
/// if the RTC stops ticking under us.
///
/// The bound is a little over two seconds of spinning at 144 MHz, and
/// the edge it waits for is at most one second away. It used to be
/// 200 million iterations, about seven seconds, twice: with a stopped
/// or frozen RTC this task then held the CPU at priority 1 for a
/// quarter of a minute and the console looked dead. Being generous
/// with a busy-wait bound is not free.
fn edge_cycles(last: u32) -> Option<(u32, u32)> {
    for _ in 0..60_000_000u32 {
        let s = seconds();
        if s != last {
            return Some((unsafe { read_volatile(DWT_CYCCNT as *const u32) }, s));
        }
    }
    None
}

/// Measure the core clock across one RTC second and cache the result.
/// Call once from a low-priority boot task; the two edge captures
/// busy-poll only briefly (the coarse phase sleeps).
pub fn calibrate() -> Option<u32> {
    if !hib_init() {
        return None;
    }
    unsafe {
        write_volatile(DEMCR as *mut u32, read_volatile(DEMCR as *const u32) | (1 << 24));
        write_volatile(DWT_CTRL as *mut u32, read_volatile(DWT_CTRL as *const u32) | 1);
    }

    // Find the tick phase coarsely (10 ms quanta), so the precise
    // busy-polls below each cover only the last stretch of a second.
    let mut s = seconds();
    let mut ticked = false;
    for _ in 0..300 {
        thyra_kernel::sched::sleep_ms(10);
        let now = seconds();
        if now != s {
            s = now;
            ticked = true;
            break;
        }
    }
    if !ticked {
        return None;
    }

    thyra_kernel::sched::sleep_ms(900);
    let (t0, s0) = edge_cycles(s)?;
    thyra_kernel::sched::sleep_ms(900);
    let (t1, _) = edge_cycles(s0)?;

    let hz = t1.wrapping_sub(t0);
    // Sanity: a Cortex-M4 answer lives between the boot clock and the
    // part's ceiling; anything else means a broken reference.
    if !(10_000_000..=200_000_000).contains(&hz) {
        return None;
    }
    MEASURED_HZ.store(hz, Ordering::Relaxed);
    Some(hz)
}

/// The cached measurement (0 until [`calibrate`] has finished).
pub fn measure_cpu_hz() -> u32 {
    MEASURED_HZ.load(Ordering::Relaxed)
}
