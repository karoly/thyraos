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
const RTMCTL_ACC: u32 = 1 << 5; // allow reading the entropy registers
const RTMCTL_ENT_VAL: u32 = 1 << 10; // a fresh entropy block is ready
const RTMCTL_ERR: u32 = 1 << 12; // a statistical check failed
const RTMCTL_PRGM: u32 = 1 << 16; // 1 = program mode, 0 = run mode

// Frequency-count maximum check disabled: the on-chip ring oscillator's
// rate varies enough that the default max check trips spuriously; the
// minimum check and the other statistical checks still run.
const RTFRQMAX_DISABLE: u32 = 1 << 20;

/// Entropy delay: TRNG samples the oscillator this many cycles apart.
const ENT_DELAY: u32 = 3200;
/// Samples taken per entropy generation.
const SAMP_SIZE: u32 = 512;
/// Frequency-count minimum. The ring oscillator's count over the
/// sample window on this part is well under the reference manual's
/// `ent_delay/4`, so a low floor is used and the maximum check is
/// disabled; the other statistical checks (poker, monobit, runs) still
/// guard the raw entropy. Confirmed on the board.
const FRQMIN: u32 = 4;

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
    /// The entropy source's statistical self-tests fail at the
    /// reference-manual default entropy delay (3200) on many i.MX
    /// parts; the fix, mirroring the Linux CAAM driver, is to retry
    /// with a longer delay until a block validates. `true` on success.
    pub fn init(&self) -> bool {
        for &ent_delay in &[ENT_DELAY, 4000, 6000, 8000, 12000] {
            self.configure(ent_delay, FRQMIN);
            let m = self.probe();
            if m & RTMCTL_ENT_VAL != 0 && m & RTMCTL_ERR == 0 {
                return true;
            }
        }
        false
    }

    /// Program the TRNG with an explicit entropy delay and
    /// frequency-count minimum, then enter run mode with access. A low
    /// frequency floor with the maximum check disabled keeps the
    /// (clock-ratio dependent) frequency test from tripping; the poker,
    /// monobit and run-length checks still guard the raw entropy.
    pub fn configure(&self, ent_delay: u32, frqmin: u32) {
        // Enter program mode; clear any prior error (write-1-to-clear).
        self.w(RTMCTL, RTMCTL_PRGM | RTMCTL_ERR);
        self.w(RTSDCTL, (ent_delay << 16) | SAMP_SIZE);
        self.w(RTFRQMIN, frqmin);
        self.w(RTFRQMAX, RTFRQMAX_DISABLE);
        // Leave program mode into run mode with entropy access enabled.
        self.w(RTMCTL, RTMCTL_ACC);
    }

    /// Wait (bounded) for the TRNG to signal a valid entropy block.
    /// Returns the RTMCTL value: `& RTMCTL_ENT_VAL` set on success,
    /// `& RTMCTL_ERR` set on a statistical-check failure. The bound is
    /// small so a stuck TRNG can never hang the caller.
    pub fn probe(&self) -> u32 {
        let mut tries = 200_000u32;
        loop {
            let m = self.r(RTMCTL);
            if m & (RTMCTL_ENT_VAL | RTMCTL_ERR) != 0 || tries == 0 {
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

    /// Fill `out` with TRNG entropy, in 64-byte rounds. Returns false
    /// if the TRNG faults (statistical-check error) or never signals
    /// ready within a bounded wait.
    pub fn fill(&self, out: &mut [u8]) -> bool {
        let mut off = 0;
        while off < out.len() {
            // Ask for access and wait for a fresh entropy block.
            self.w(RTMCTL, self.r(RTMCTL) | RTMCTL_ACC);
            let mut tries = 2_000_000u32;
            loop {
                let mctl = self.r(RTMCTL);
                if mctl & RTMCTL_ERR != 0 {
                    // Clear the error (write-1-to-clear) and give up.
                    self.w(RTMCTL, mctl | RTMCTL_ERR);
                    return false;
                }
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
