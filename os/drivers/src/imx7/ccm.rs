//! i.MX7 clock control for the Cortex-A7 core domain.
//!
//! Two pieces of hardware set the core clock. `PLL_ARM` in the analog
//! block multiplies the 24 MHz crystal, and a *root slice* in the CCM
//! picks a source for the A7 and divides it twice. The core rate is
//!
//! ```text
//! source / (pre + 1) / (post + 1)
//! ```
//!
//! The PLL only locks between `DIV_SELECT` 54 and 108, which is
//! 648 MHz to 1296 MHz. Every rate below that comes from the post
//! divider instead, which is why a caller states a PLL divider *and* a
//! post divider rather than a frequency: the split is not derivable
//! from the answer, and picking it silently would hide which knob a
//! given rate actually moved.
//!
//! Nothing here knows what voltage a rate needs. That pairing is the
//! board's, and it is the board that must raise the supply before
//! asking for more clock.

use core::ptr::{read_volatile, write_volatile};

/// The crystal behind PLL_ARM and the root's bypass input.
pub const OSC_HZ: u32 = 24_000_000;

/// `DIV_SELECT` bounds. Outside these the PLL will not lock, so a
/// request naming them is refused rather than attempted.
pub const PLL_DIV_MIN: u32 = 54;
pub const PLL_DIV_MAX: u32 = 108;

/// Root slices begin here and are 0x80 bytes apart; the A7 core is the
/// first of them.
const ROOT_A7: usize = 0x8000;

/// Clock gates begin here and are 0x10 bytes apart, one per peripheral.
const CCGR_BASE: usize = 0x4000;
const CCGR_STRIDE: usize = 0x10;
/// The low two bits are the domain the gate is open in; 0b11 is "all of
/// them", which is what a driver that does not manage low-power states
/// should ask for.
const CCGR_ALL_DOMAINS: u32 = 0b11;

/// Open a peripheral's clock gate.
///
/// A peripheral whose gate is shut does not merely fail to work: reads
/// of its registers return nothing meaningful and writes are dropped,
/// which reads exactly like a driver that has the wrong address. The
/// bootloader opens the gates it needs and no others, so anything it
/// did not use starts out shut.
///
/// # Safety
/// `ccm_base` must be the CCM block and `index` a real gate on this
/// part; a wrong index turns on somebody else's clock.
pub unsafe fn ccgr_on(ccm_base: usize, index: usize) {
    let reg = (ccm_base + CCGR_BASE + index * CCGR_STRIDE) as *mut u32;
    write_volatile(reg, read_volatile(reg) | CCGR_ALL_DOMAINS);
}

/// Whether a peripheral's clock gate is open in any domain.
///
/// # Safety
/// As [`ccgr_on`].
pub unsafe fn ccgr_is_on(ccm_base: usize, index: usize) -> bool {
    let reg = (ccm_base + CCGR_BASE + index * CCGR_STRIDE) as *const u32;
    read_volatile(reg) & CCGR_ALL_DOMAINS != 0
}

// Target-root fields.
const ROOT_ON: u32 = 1 << 28;
const MUX_SHIFT: u32 = 24;
const MUX_MASK: u32 = 0x7 << MUX_SHIFT;
const PRE_SHIFT: u32 = 16;
const PRE_MASK: u32 = 0x7 << PRE_SHIFT;
const POST_MASK: u32 = 0x3f;

// Root mux selections that matter here.
const MUX_OSC_24M: u32 = 0;
const MUX_PLL_ARM: u32 = 1;

// PLL_ARM, in the analog block.
const PLL_ARM: usize = 0x60;
const PLL_DIV_SELECT: u32 = 0x7f;
const PLL_POWERDOWN: u32 = 1 << 12;
const PLL_BYPASS: u32 = 1 << 16;
const PLL_LOCK: u32 = 1 << 31;

/// Polls waiting for the PLL to lock. Lock takes microseconds; this is
/// long enough to be certain and short enough that a PLL which will
/// never lock does not hang the machine at 24 MHz for ever.
const LOCK_SPINS: u32 = 1_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClockError {
    /// A `DIV_SELECT` outside the range the PLL can lock at.
    PllRange,
    /// A post divider outside the field's 1 to 64.
    DividerRange,
    /// The PLL did not report lock. The core has been left on the
    /// crystal, which is slow but running.
    NoLock,
}

pub struct ArmClock {
    ccm: usize,
    anatop: usize,
}

impl ArmClock {
    /// # Safety
    /// `ccm` and `anatop` must be this SoC's CCM and analog blocks, and
    /// nothing else may reprogram the A7 clock behind this.
    pub const unsafe fn new(ccm: usize, anatop: usize) -> Self {
        ArmClock { ccm, anatop }
    }

    fn rd(&self, addr: usize) -> u32 {
        // SAFETY: both blocks are valid MMIO by the constructor's
        // contract and every offset here is inside them.
        unsafe { read_volatile(addr as *const u32) }
    }

    fn wr(&self, addr: usize, v: u32) {
        // SAFETY: as `rd`.
        unsafe { write_volatile(addr as *mut u32, v) }
    }

    fn root(&self) -> u32 {
        self.rd(self.ccm + ROOT_A7)
    }

    fn set_root(&self, v: u32) {
        self.wr(self.ccm + ROOT_A7, v)
    }

    fn pll(&self) -> u32 {
        self.rd(self.anatop + PLL_ARM)
    }

    /// PLL_ARM's output, or zero when it is powered down. A bypassed
    /// PLL passes the crystal straight through.
    pub fn pll_hz(&self) -> u32 {
        let reg = self.pll();
        if reg & PLL_POWERDOWN != 0 {
            return 0;
        }
        if reg & PLL_BYPASS != 0 {
            return OSC_HZ;
        }
        OSC_HZ / 2 * (reg & PLL_DIV_SELECT)
    }

    /// The PLL's current multiplier.
    pub fn pll_div(&self) -> u32 {
        self.pll() & PLL_DIV_SELECT
    }

    /// The two root dividers, as the numbers they divide by.
    pub fn dividers(&self) -> (u32, u32) {
        let r = self.root();
        (((r & PRE_MASK) >> PRE_SHIFT) + 1, (r & POST_MASK) + 1)
    }

    /// Whether the A7 is running off PLL_ARM rather than the crystal.
    pub fn on_pll(&self) -> bool {
        (self.root() & MUX_MASK) >> MUX_SHIFT == MUX_PLL_ARM
    }

    /// The core clock as the hardware is currently configured.
    pub fn hz(&self) -> u32 {
        let src = if self.on_pll() { self.pll_hz() } else { OSC_HZ };
        let (pre, post) = self.dividers();
        src / pre / post
    }

    /// What `set` would produce, without touching anything.
    pub fn rate_of(pll_div: u32, post: u32) -> u32 {
        OSC_HZ / 2 * pll_div / post
    }

    /// Retune the core clock to `OSC / 2 * pll_div / post`.
    ///
    /// The core is parked on the crystal while the PLL is retuned,
    /// because a PLL cannot be reprogrammed underneath the core it is
    /// clocking. Everything still runs during that window, just at
    /// 24 MHz; peripherals are on their own roots and do not notice.
    ///
    /// The caller must hold off interrupts and other cores for the
    /// duration, and must have already raised the core supply if this
    /// is a step upwards.
    pub fn set(&mut self, pll_div: u32, post: u32) -> Result<(), ClockError> {
        if !(PLL_DIV_MIN..=PLL_DIV_MAX).contains(&pll_div) {
            return Err(ClockError::PllRange);
        }
        if post == 0 || post > 64 {
            return Err(ClockError::DividerRange);
        }

        // Park on the crystal, and set the dividers while they are
        // harmless: at 24 MHz nothing is over-clocked whatever they say.
        let parked = (self.root() & !(MUX_MASK | PRE_MASK | POST_MASK))
            | ROOT_ON
            | (MUX_OSC_24M << MUX_SHIFT)
            | (post - 1);
        self.set_root(parked);

        if self.pll_div() != pll_div {
            let reg = (self.pll() & !(PLL_DIV_SELECT | PLL_POWERDOWN | PLL_BYPASS)) | pll_div;
            self.wr(self.anatop + PLL_ARM, reg);
            let mut locked = false;
            for _ in 0..LOCK_SPINS {
                if self.pll() & PLL_LOCK != 0 {
                    locked = true;
                    break;
                }
            }
            if !locked {
                // Stay on the crystal. Slow beats a core clocked by an
                // unlocked PLL, which is not a frequency at all.
                return Err(ClockError::NoLock);
            }
        }

        self.set_root((parked & !MUX_MASK) | (MUX_PLL_ARM << MUX_SHIFT));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_documented_operating_points_come_from_whole_multipliers() {
        // 24 MHz / 2 * div, which is the only arithmetic the PLL does.
        assert_eq!(ArmClock::rate_of(66, 1), 792_000_000);
        assert_eq!(ArmClock::rate_of(83, 1), 996_000_000);
        // Everything below the PLL's floor is the post divider's work.
        assert_eq!(ArmClock::rate_of(66, 2), 396_000_000);
        assert_eq!(ArmClock::rate_of(66, 4), 198_000_000);
    }

    #[test]
    fn the_pll_floor_is_why_low_rates_need_a_divider() {
        // 198 MHz as a PLL multiplier would be DIV_SELECT 16.5, and
        // even rounded it is far below the 54 the PLL can lock at.
        assert!(198_000_000 * 2 / OSC_HZ < PLL_DIV_MIN);
        assert_eq!(ArmClock::rate_of(PLL_DIV_MIN, 1), 648_000_000);
        assert_eq!(ArmClock::rate_of(PLL_DIV_MAX, 1), 1_296_000_000);
    }
}
