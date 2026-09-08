//! The true random number generator (UM11126 47.15).
//!
//! The manual's revision 1B procedure, which is the one this driver
//! implements: clock and reset the block, select the fastest counter
//! clock (`COUNTER_CFG.CLOCK_SEL` 4) and activate the online
//! chi-squared test, and wait until the test's minimum has come down
//! below its maximum; if the maximum is still above 4, back off with
//! `SHIFT4X` and try again (47.15.5). A word is read only when
//! `COUNTER_VAL.REFRESH_CNT` has reached 31, and the next read waits
//! for the chi-squared maximum to be at or below 4 again (47.15.6).
//! Reading before that returns a number the manual does not vouch for.
//! An unclocked RNG halts the bus on access (47.15.8), so the clock
//! goes on first, always.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const RNG: usize = 0x4003_A000;
const RANDOM_NUMBER: usize = RNG + 0x00;
const COUNTER_VAL: usize = RNG + 0x08;
const COUNTER_CFG: usize = RNG + 0x0C;
const ONLINE_TEST_CFG: usize = RNG + 0x10;
const ONLINE_TEST_VAL: usize = RNG + 0x14;

const PDRUNCFGCLR0: usize = 0x4002_0000 + 0xC8;
const PDEN_RNG: u32 = 1 << 22;

const REFRESH_CNT_SHIFT: u32 = 8;
const REFRESH_CNT_MASK: u32 = 0x1F;
/// `COUNTER_CFG.MODE`: 0 counter disabled, 1 update once, 2 free
/// running with the "enhanced entropy refill" (UM11126 Table 1012).
/// The manual's start-up leaves it unsaid and NXP's driver preserves
/// whatever it finds; a write that cleared it to 0 left `REFRESH_CNT`
/// at zero for ever and every read waiting.
const MODE_FREE_RUNNING: u32 = 2;
const CLOCK_SEL_SHIFT: u32 = 2;
const SHIFT4X_SHIFT: u32 = 5;
const ACTIVATE: u32 = 1;
const MIN_CHI_SHIFT: u32 = 4;
const MAX_CHI_SHIFT: u32 = 8;

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn chi() -> (u32, u32) {
    let v = reg(ONLINE_TEST_VAL);
    ((v >> MIN_CHI_SHIFT) & 0xF, (v >> MAX_CHI_SHIFT) & 0xF)
}

pub struct Rng {
    /// The `SHIFT4X` the online test is running at, for the status
    /// line; it only ever goes up.
    pub shift4x: u32,
}

impl Rng {
    /// Run the online test at the current `SHIFT4X` until it settles.
    /// "Settled" is NXP's own test, wrap included: the loop runs while
    /// min exceeds max minus one, so a maximum of zero counts as
    /// settled at once (the subtraction wraps and nothing exceeds it).
    /// Waiting for min strictly below max instead never returned on
    /// this board.
    fn accumulate(&self) -> bool {
        set(COUNTER_CFG, MODE_FREE_RUNNING | (4 << CLOCK_SEL_SHIFT) | (self.shift4x << SHIFT4X_SHIFT));
        set(ONLINE_TEST_CFG, ACTIVATE);
        for _ in 0..1_000_000u32 {
            let (min, max) = chi();
            if min <= max.wrapping_sub(1) {
                return true;
            }
        }
        false
    }

    /// While the test's maximum is above 4, back off with `SHIFT4X`
    /// and run the test again (47.15.5, and NXP's driver). False if
    /// the maximum never comes down with `SHIFT4X` at its limit.
    fn tune(&mut self) -> bool {
        loop {
            if chi().1 <= 4 {
                return true;
            }
            set(ONLINE_TEST_CFG, 0);
            if self.shift4x >= 7 {
                return false;
            }
            self.shift4x += 1;
            if !self.accumulate() {
                return false;
            }
        }
    }

    /// Bring the generator up through the manual's start-up and online
    /// test. `None` if the test never settles, which the manual treats
    /// as a generator not to be trusted.
    pub fn new() -> Option<Rng> {
        set(PDRUNCFGCLR0, PDEN_RNG);
        syscon::enable(syscon::RNG);
        let mut rng = Rng { shift4x: 0 };
        if !rng.accumulate() || !rng.tune() {
            return None;
        }
        Some(rng)
    }

    /// The next word the manual vouches for: read once the refresh
    /// counter reaches 31, then re-tune if the online test complains.
    /// `None` if the block stops refreshing or cannot be tuned.
    pub fn next(&mut self) -> Option<u32> {
        set(ONLINE_TEST_CFG, ACTIVATE);
        let mut ready = false;
        for _ in 0..4_000_000u32 {
            if (reg(COUNTER_VAL) >> REFRESH_CNT_SHIFT) & REFRESH_CNT_MASK >= 31 {
                ready = true;
                break;
            }
        }
        if !ready {
            return None;
        }
        let v = reg(RANDOM_NUMBER);
        if !self.tune() {
            return None;
        }
        Some(v)
    }
}

/// `(RANDOM_NUMBER, COUNTER_VAL, COUNTER_CFG, ONLINE_TEST_VAL)` as
/// they stand, for a status line that shows the block's own view.
pub fn raw() -> (u32, u32, u32, u32) {
    (reg(RANDOM_NUMBER), reg(COUNTER_VAL), reg(COUNTER_CFG), reg(ONLINE_TEST_VAL))
}

impl thyra_hal::Rng for Rng {
    fn next_u32(&mut self) -> Option<u32> {
        self.next()
    }

    fn fill(&mut self, buf: &mut [u8]) -> bool {
        for chunk in buf.chunks_mut(4) {
            let Some(w) = self.next() else { return false };
            for (b, src) in chunk.iter_mut().zip(w.to_le_bytes()) {
                *b = src;
            }
        }
        true
    }
}
