//! i.MX7 CAAM TRNG: raw hardware entropy, read directly from the
//! TRNG's entropy registers.
//!
//! This is the simple, self-contained path: no job rings, descriptors,
//! or DMA. The TRNG is configured once in program mode (sampling and
//! frequency-check parameters), then run-mode reads pull 64 bytes of
//! entropy at a time out of RTENT0..RTENT15. It does not touch the
//! deterministic RNG or any secure-key state, so it is safe even where
//! the boot loader never instantiated the CAAM RNG (this board's U-Boot
//! does not).
//!
//! Register offsets and bits are from the i.MX7D reference manual's
//! CAAM RNG block and the kernel's TRNG-as-hwrng support.

use core::ptr::{read_volatile, write_volatile};

// Offsets from the CAAM base to the RNG (rng4tst) registers.
const RTMCTL: usize = 0x600; // misc control
const RTSDCTL: usize = 0x610; // seed control (entropy delay, sample size)
const RTFRQMIN: usize = 0x618; // frequency-count minimum limit
const RTFRQMAX: usize = 0x61c; // frequency-count maximum limit
const RDSTA: usize = 0x6c0; // DRNG status (instantiation state)
const RTENT0: usize = 0x640; // first of 16 entropy registers
const RTENT_COUNT: usize = 16;

// RTMCTL bits.
const RTMCTL_SAMP_MASK: u32 = 0b11; // how the oscillator is sampled
/// Raw samples into both the entropy shifter and the statistical
/// checker. This is the part's own reset default, and what the
/// reference driver selects; the alternative de-biases the stream
/// before the checker sees it, which needs about four times as many
/// raw samples and moves every count out of the range the checker's
/// default limits describe.
const RTMCTL_SAMP_RAW: u32 = 0b01;
const RTMCTL_ACC: u32 = 1 << 5; // allow reading the entropy registers
const RTMCTL_RST_DEF: u32 = 1 << 6; // restore the check limits, self-clearing
const RTMCTL_ENT_VAL: u32 = 1 << 10; // a fresh entropy block is ready
const RTMCTL_PRGM: u32 = 1 << 16; // 1 = program mode, 0 = run mode

/// Entropy delay: the TRNG samples the oscillator this many cycles
/// apart. The reference driver starts here and doubles on failure.
const ENT_DELAY: u32 = 3200;
/// The reference driver's ceiling; past this the part is not going to
/// produce entropy that satisfies its own checker.
const ENT_DELAY_MAX: u32 = 12800;
/// Samples taken per entropy generation.
const SAMP_SIZE: u32 = 512;

/// How long boot is willing to wait for each attempt. Every register
/// read here crosses to a peripheral mapped Device, so these are much
/// slower than instructions: this is a fraction of a second, not the
/// microseconds the number suggests. Boot pays it three times at worst
/// and must not stall visibly for a source it can do without.
const BOOT_SPINS: u32 = 300_000;

/// What the shell command waits, which is long enough to cover a whole
/// generation of 512 samples at the widest spacing the part accepts.
const PATIENT_SPINS: u32 = 20_000_000;

pub struct CaamRng {
    base: usize,
}

impl CaamRng {
    /// # Safety
    /// `base` must be the CAAM block's MMIO base, mapped device memory.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn w(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// Configure and start the TRNG so it produces validated entropy.
    ///
    /// The statistical checks fail at the reference manual's default
    /// entropy delay on many i.MX parts, and the remedy is the same one
    /// the reference driver uses: try again with the oscillator sampled
    /// further apart. `true` once a block validates.
    pub fn init(&self) -> bool {
        let mut ent_delay = ENT_DELAY;
        while ent_delay <= ENT_DELAY_MAX {
            self.configure(ent_delay);
            if self.probe_for(BOOT_SPINS) & RTMCTL_ENT_VAL != 0 {
                return true;
            }
            ent_delay *= 2;
        }
        false
    }

    /// Program the TRNG with an entropy delay and start it.
    ///
    /// The frequency limits are derived from the delay rather than
    /// fixed, because the count they bound is a count of oscillator
    /// edges within one delay: a quarter of it and sixteen times it are
    /// what the reference driver uses, and they scale with the delay by
    /// construction.
    ///
    /// Every write to the control register preserves the bits it is not
    /// setting. Writing it whole is how this went wrong before: it
    /// silently reset the oscillator divider and the sampling mode to
    /// zero, and zero is not this part's default for either.
    pub fn configure(&self, ent_delay: u32) {
        // Program mode, and restore the statistical check limits, which
        // are sized for the sample count and must match it.
        self.rmw(RTMCTL, RTMCTL_PRGM | RTMCTL_ACC | RTMCTL_RST_DEF, 0);
        self.w(RTFRQMIN, ent_delay >> 2);
        self.w(RTFRQMAX, ent_delay << 4);
        self.w(RTSDCTL, (ent_delay << 16) | SAMP_SIZE);
        self.rmw(RTMCTL, RTMCTL_SAMP_RAW, RTMCTL_SAMP_MASK);
        // Run mode, keeping the access that lets the entropy registers
        // be read directly.
        self.rmw(RTMCTL, RTMCTL_ACC, RTMCTL_PRGM);
    }

    /// Read, modify, write. `set` wins over `clear`.
    fn rmw(&self, off: usize, set: u32, clear: u32) {
        self.w(off, (self.r(off) & !clear) | set);
    }

    /// Wait (bounded) for the TRNG to signal a valid entropy block, and
    /// return the control word it finished with.
    ///
    /// Only the valid bit is waited on. An earlier version also gave up
    /// on bit 12 of that register, believing it to be a
    /// statistical-check failure that latched until cleared. It is not:
    /// it tracks run mode, so it is set on the very first read after
    /// the TRNG starts, and this returned immediately every time and
    /// reported the hardware broken. Every one of the seven checks was
    /// in fact passing, which is how the mistake was found: the counts
    /// were read out of the part and compared against its own limits.
    ///
    /// A whole generation is 512 samples spaced by the entropy delay,
    /// so the wait is long by the standards of a register poll. It is
    /// still bounded, because a source that never validates must not be
    /// able to hold up a boot for ever.
    pub fn probe(&self) -> u32 {
        self.probe_for(PATIENT_SPINS)
    }

    /// [`probe`] with an explicit budget, because boot and
    /// investigation want very different ones.
    pub fn probe_for(&self, mut tries: u32) -> u32 {
        loop {
            let m = self.r(RTMCTL);
            if m & RTMCTL_ENT_VAL != 0 || tries == 0 {
                return m;
            }
            tries -= 1;
            core::hint::spin_loop();
        }
    }

    /// The DRNG instantiation status (RDSTA); 0 in the low bits means
    /// the boot loader left the RNG uninstantiated, which is expected
    /// here. Exposed for bring-up diagnostics.
    pub fn rdsta(&self) -> u32 {
        self.r(RDSTA)
    }

    /// The raw control/status word, for diagnostics.
    pub fn rtmctl(&self) -> u32 {
        self.r(RTMCTL)
    }

    /// Fill `out` with TRNG entropy, in 64-byte rounds. Returns false if
    /// the TRNG never signals ready within a bounded wait.
    pub fn fill(&self, out: &mut [u8]) -> bool {
        let mut off = 0;
        while off < out.len() {
            // Ask for access and wait for a fresh entropy block.
            self.rmw(RTMCTL, RTMCTL_ACC, 0);
            let mut tries = 20_000_000u32;
            loop {
                let mctl = self.r(RTMCTL);
                if mctl & RTMCTL_ENT_VAL != 0 {
                    break;
                }
                tries -= 1;
                if tries == 0 {
                    return false;
                }
                core::hint::spin_loop();
            }
            // Drain the 16 entropy words; reading them starts the next
            // round. Reading RTENT0..15 in order clears ENT_VAL.
            for i in 0..RTENT_COUNT {
                if off >= out.len() {
                    // Still finish reading the block so the next round
                    // regenerates cleanly.
                    let _ = self.r(RTENT0 + i * 4);
                    continue;
                }
                let w = self.r(RTENT0 + i * 4).to_le_bytes();
                let take = (out.len() - off).min(4);
                out[off..off + take].copy_from_slice(&w[..take]);
                off += take;
            }
        }
        true
    }
}

impl thyra_hal::Rng for CaamRng {
    fn next_u32(&mut self) -> Option<u32> {
        let mut b = [0u8; 4];
        if (*self).fill(&mut b) {
            Some(u32::from_le_bytes(b))
        } else {
            None
        }
    }

    fn fill(&mut self, buf: &mut [u8]) -> bool {
        (*self).fill(buf)
    }
}
