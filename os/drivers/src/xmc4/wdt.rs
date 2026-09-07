//! The watchdog timer, and why the part last reset.
//!
//! The two belong together: the watchdog's whole purpose is to cause a
//! reset, and the only way to prove it did is to read the reason
//! afterwards. `SCU_RESET.RSTSTAT` keeps that reason across the reset
//! it describes, so a board that bit its own watchdog says so on the
//! way back up.
//!
//! The timer counts up on fWDT and resets the part when it passes the
//! upper bound in `WUB`. Servicing it writes a magic word to `SRV`,
//! which is the RM's own mechanism against a stuck write: an address
//! decoded by accident does not carry 0xABADCAFE.
//!
//! fWDT is the internal fast oscillator at 24 MHz, undivided: the reset
//! value of `WDTCLKCR` selects it (`WDTSEL` = 0) with `WDTDIV` = 0, and
//! nothing on this board changes it. It is deliberately independent of
//! the PLL, so a watchdog still bites after a clock configuration goes
//! wrong, which is most of the point.

use core::ptr::{read_volatile, write_volatile};

use super::scu;

const WDT: usize = 0x5000_8000;
const CTR: usize = WDT + 0x04;
const SRV: usize = WDT + 0x08;
const TIM: usize = WDT + 0x0C;
const WLB: usize = WDT + 0x10;
const WUB: usize = WDT + 0x14;

const CTR_ENB: u32 = 1 << 0;
/// Debug Suspend, and it reads the opposite way round to the name: 0
/// stops the timer during halting-mode debug, 1 keeps it running. It
/// stays clear here, so a breakpoint near the watchdog does not reboot
/// the board out from under whoever set it.

/// The word `SRV` accepts; anything else is ignored.
const SERVICE_MAGIC: u32 = 0xABAD_CAFE;

/// The nominal watchdog clock: the internal fast oscillator,
/// undivided (`WDTCLKCR` selects it and divides by one at reset).
///
/// Nominal is all it is. The reference manual says of fOFI that it "is
/// never an accurate 24 MHz", and on this board the counter measures
/// far enough from 24 MHz that a timeout computed from this number
/// would be wrong by more than an order of magnitude. It is the
/// fallback for when the measurement cannot run, nothing more:
/// [`measure_hz`] is what [`arm`] actually uses.
pub const WDT_HZ_NOMINAL: u32 = 24_000_000;

/// Clock gate and reset, both bit 1 of the third set.
const PERIPH2_WDT: u32 = 1 << 1;

/// And the clock *domain* enable, which is a separate thing from the
/// peripheral gate above. Without it the counter sits at zero and the
/// watchdog never bites, while every register still reads back exactly
/// what was written, so it looks armed and is not. CCU4 on this part
/// has the identical trap one bit over (`CCUCEN`).
const CLKSET: usize = 0x5000_4604;
const CLKSET_WDTCEN: u32 = 1 << 5;

const RSTSTAT: usize = 0x5000_4400;
const RSTCLR: usize = 0x5000_4408;
const RSTCLR_RSCLR: u32 = 1 << 0;

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// Arm the watchdog to reset the part `ms` milliseconds after the last
/// service. Returns false if that does not fit the 32-bit counter.
///
/// The window's lower bound stays 0: a service is welcome at any time.
/// The upper bound is the timeout. Once armed the watchdog cannot be
/// disarmed by software, which is the RM's design and not an oversight
/// here: from this call on, something must keep servicing it.
pub fn arm(ms: u32) -> bool {
    let hz = measure_hz();
    let Some(ticks) = (hz / 1000).checked_mul(ms) else {
        return false;
    };
    set(WUB, ticks);
    set(SRV, SERVICE_MAGIC); // start the window from a known count
    true
}

/// Start the counter and measure how fast it actually runs, in hertz.
///
/// The watchdog cannot be disarmed once enabled, so this leaves it
/// running with the widest possible window; [`arm`] narrows it
/// immediately afterwards. Measuring takes about 20 ms against the
/// CCU4 microsecond timebase, which is derived from the PLL and so is
/// independent of the oscillator being measured.
///
/// Falls back to [`WDT_HZ_NOMINAL`] if the timebase is not running,
/// since a wrong timeout beats dividing by zero.
pub fn measure_hz() -> u32 {
    scu::enable_set2_with_reset(PERIPH2_WDT);
    set(CLKSET, CLKSET_WDTCEN);
    set(WLB, 0);
    set(WUB, u32::MAX); // as long as possible while measuring
    set(SRV, SERVICE_MAGIC);
    set(CTR, reg(CTR) | CTR_ENB);

    // Against the kernel's tick rather than the CCU4 microsecond
    // timebase: the tick comes from SysTick on the PLL, which is the
    // one clock on this board already proven against the crystal.
    const WINDOW_MS: u32 = 200;
    let c0 = reg(TIM);
    thyra_kernel::sched::sleep_ms(WINDOW_MS);
    let ticks = reg(TIM).wrapping_sub(c0);
    if ticks == 0 {
        return WDT_HZ_NOMINAL;
    }
    ((ticks as u64 * 1000) / WINDOW_MS as u64) as u32
}

/// Kick it. Cheap enough to call from a periodic task.
pub fn service() {
    set(SRV, SERVICE_MAGIC);
}

pub fn armed() -> bool {
    reg(CTR) & CTR_ENB != 0
}

/// The current count and the bound it is racing, both in fWDT ticks.
pub fn count() -> (u32, u32) {
    (reg(TIM), reg(WUB))
}

/// Service pulse width and control, for a status line.
pub fn ctr() -> u32 {
    reg(CTR)
}

/// Why the part last reset, as the byte `RSTSTAT` reported and a name
/// for it.
///
/// `RSTSTAT` accumulates: nothing clears it but `RSTCLR.RSCLR`, so a
/// part left alone reports every cause since power-on at once, which
/// is how this first read came back as 0x0f. So the first call latches
/// the value and clears the register, and every call after returns the
/// latch. From then on each reset reports only its own cause.
///
/// Even latched it is a bit per cause rather than an enum, because one
/// reset really can have two (a lockup that also trips the watchdog),
/// so this names the most specific bit present.
pub fn last_reset() -> (u32, &'static str) {
    use core::sync::atomic::{AtomicU32, Ordering};
    /// The latch, with bit 8 as "captured" so that a genuine 0 is
    /// distinguishable from "not read yet".
    static LATCH: AtomicU32 = AtomicU32::new(0);
    const CAPTURED: u32 = 1 << 8;

    let raw = match LATCH.load(Ordering::Relaxed) {
        0 => {
            let raw = reg(RSTSTAT) & 0xff;
            set(RSTCLR, RSTCLR_RSCLR);
            LATCH.store(raw | CAPTURED, Ordering::Relaxed);
            raw
        }
        latched => latched & 0xff,
    };
    let name = if raw & 1 << 5 != 0 {
        "watchdog"
    } else if raw & 1 << 4 != 0 {
        "CPU lockup"
    } else if raw & 1 << 7 != 0 {
        "parity error"
    } else if raw & 1 << 3 != 0 {
        "CPU system reset (software)"
    } else if raw & 1 << 2 != 0 {
        "supply voltage (PV)"
    } else if raw & 1 << 1 != 0 {
        "debugger (SWD)"
    } else if raw & 1 != 0 {
        "power-on"
    } else {
        "not recorded"
    };
    (raw, name)
}
