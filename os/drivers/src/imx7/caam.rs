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
        // Program mode. The access bit goes on here because the source
        // is being written to, and comes off again below.
        //
        // The limits are deliberately left alone. Restoring them to
        // their defaults looks harmless and was tried: the bit that
        // does it resets more of the source than its name suggests, and
        // the reference driver does not touch it in this sequence.
        self.rmw(RTMCTL, RTMCTL_PRGM | RTMCTL_ACC, 0);
        self.w(RTFRQMIN, ent_delay >> 2);
        self.w(RTFRQMAX, ent_delay << 4);
        self.w(RTSDCTL, (ent_delay << 16) | SAMP_SIZE);
        self.rmw(RTMCTL, RTMCTL_SAMP_RAW, RTMCTL_SAMP_MASK);
        // Run mode, and hand the entropy source back to the hardware.
        //
        // Clearing the access bit is the point. It means "software is
        // reading the entropy registers", and while it is set the
        // generator cannot draw from the source: asking it to
        // instantiate in that state is answered with a hardware error
        // from the generator itself, at the offending descriptor's
        // index. That is precisely what this board reported.
        self.rmw(RTMCTL, 0, RTMCTL_PRGM | RTMCTL_ACC);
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


// ---- job rings -------------------------------------------------------------
// Reading the entropy registers directly never produced a validated
// block on this part, in any configuration: both sampling modes, the
// oscillator divided by one, two and four, every entropy delay the part
// accepts, and the statistical limits both derived and reset to their
// defaults. All seven checks passed each time and the valid bit never
// came on.
//
// So this takes the path the reference drivers take. The engine is not
// really driven through its registers at all: it is given a small
// program in memory, called a descriptor, through a ring of them, and
// it writes back a status when it has run one. Instantiating the
// deterministic generator is one such program, and asking it for random
// bytes is another.

/// The engine's inventory of what it was built with: how many of each
/// unit, and which version of each.
const CHAVID_LS: usize = 0xfec;
const CHANUM_LS: usize = 0xff4;

/// Job ring `n` lives one 4 KiB page past the block base, per ring.
pub const fn job_ring_base(caam_base: usize, n: usize) -> usize {
    caam_base + 0x1000 * (n + 1)
}

// Ring registers. The two halves of each ring address are in the order
// this family uses, high word first.
const IRBA_H: usize = 0x00;
const IRBA_L: usize = 0x04;
const IRS: usize = 0x0c;
const IRJA: usize = 0x1c;
const ORBA_H: usize = 0x20;
const ORBA_L: usize = 0x24;
const ORS: usize = 0x2c;
const ORJR: usize = 0x34;
const ORSF: usize = 0x3c;
const JRINT: usize = 0x4c;
const JRCR: usize = 0x6c;

const JRCR_RESET: u32 = 0x01;
const JRINT_ERR_HALT_MASK: u32 = 0xc;
const JRINT_ERR_HALT_INPROGRESS: u32 = 0x4;

/// Slots in each ring. One job is ever in flight here; four is what the
/// reference driver uses and costs a handful of words.
const RING_SLOTS: u32 = 4;

// Descriptor words. A descriptor is a header carrying its own length
// followed by commands. These shifts and selectors are the engine's
// instruction encoding, taken from the reference driver's headers.
const CMD_SHIFT: u32 = 27;
const CMD_OPERATION: u32 = 0x10 << CMD_SHIFT;
const CMD_DESC_HDR: u32 = 0x16 << CMD_SHIFT;
const CMD_FIFO_STORE: u32 = 0x0c << CMD_SHIFT;
const HDR_ONE: u32 = 0x0080_0000;
const OP_TYPE_CLASS1_ALG: u32 = 0x02 << 24;
const OP_ALG_ALGSEL_RNG: u32 = 0x50 << 16;
/// Instantiate rather than generate.
const OP_ALG_AS_INIT: u32 = 1 << 2;
/// Prediction resistance, which is what makes it reseed from the
/// entropy source rather than run on from what it already has.
const OP_ALG_PR_ON: u32 = 0x02;
const FIFOST_TYPE_RNGSTORE: u32 = 0x34 << 16;

/// Where a job ring's memory goes within the region it is given. The
/// engine reads and writes all of it by itself, so the region must be
/// mapped so that this core does not cache it.
const OFF_IN_RING: usize = 0x000;
const OFF_OUT_RING: usize = 0x040;
const OFF_DESC: usize = 0x080;
const OFF_DATA: usize = 0x100;
/// The engine writes entropy here, so the caller's buffer never has to
/// be memory the engine can reach.
pub const DATA_LEN: usize = 64;
/// Bytes the driver claims from the base of that region.
pub const RAM_CLAIM: usize = 0x200;

/// Why a job did not succeed. The engine's status word is worth
/// carrying rather than flattening to a sentence: its top nibble names
/// which block objected and the rest is that block's own error code, so
/// it says where to look next.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The ring itself misbehaved, before any job ran.
    Ring(&'static str),
    /// A job ran and the engine reported this.
    Job(u32),
}

impl core::fmt::Display for Status {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Status::Ring(e) => write!(f, "{e}"),
            Status::Job(s) => write!(
                f,
                "the engine refused the job: status {s:#010x} (source {}, error {:#04x})",
                s >> 28,
                s & 0xff,
            ),
        }
    }
}

/// A CAAM job ring, and the entropy generator reached through it.
pub struct JobRing {
    base: usize,
    ram: usize,
}

impl JobRing {
    /// # Safety
    /// `base` must be a job ring's register block and `ram` a region of
    /// at least [`RAM_CLAIM`] bytes that the engine can reach and this
    /// core does not cache.
    pub const unsafe fn new(base: usize, ram: usize) -> Self {
        Self { base, ram }
    }

    fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn w(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    fn mem(&self, off: usize) -> *mut u32 {
        (self.ram + off) as *mut u32
    }

    /// Reset the ring and point the engine at this driver's rings.
    pub fn init(&self) -> Result<(), &'static str> {
        self.reset()?;
        self.w(IRBA_H, 0);
        self.w(IRBA_L, (self.ram + OFF_IN_RING) as u32);
        self.w(ORBA_H, 0);
        self.w(ORBA_L, (self.ram + OFF_OUT_RING) as u32);
        self.w(IRS, RING_SLOTS);
        self.w(ORS, RING_SLOTS);
        Ok(())
    }

    /// The two-stage reset the reference driver performs: halt the ring,
    /// then reset it, waiting for each.
    fn reset(&self) -> Result<(), &'static str> {
        self.w(JRCR, JRCR_RESET);
        let mut spins = 100_000;
        while self.r(JRINT) & JRINT_ERR_HALT_MASK == JRINT_ERR_HALT_INPROGRESS {
            spins -= 1;
            if spins == 0 {
                return Err("the job ring would not halt");
            }
            core::hint::spin_loop();
        }
        self.w(JRCR, JRCR_RESET);
        let mut spins = 100_000;
        while self.r(JRCR) & JRCR_RESET != 0 {
            spins -= 1;
            if spins == 0 {
                return Err("the job ring would not reset");
            }
            core::hint::spin_loop();
        }
        Ok(())
    }

    /// Run one descriptor and return the status the engine reports.
    /// Zero is success; anything else names where it objected.
    fn run(&self, words: &[u32]) -> Result<u32, &'static str> {
        // SAFETY: the region the caller vouched for, which nothing else
        // writes while a job is in flight.
        unsafe {
            for (i, w) in words.iter().enumerate() {
                write_volatile(self.mem(OFF_DESC + i * 4), *w);
            }
            write_volatile(self.mem(OFF_IN_RING), (self.ram + OFF_DESC) as u32);
        }
        self.w(IRJA, 1);

        let mut spins = 2_000_000;
        while self.r(ORSF) == 0 {
            spins -= 1;
            if spins == 0 {
                return Err("the engine never finished the job");
            }
            core::hint::spin_loop();
        }
        // SAFETY: the engine has written this entry and stopped.
        let status = unsafe { read_volatile(self.mem(OFF_OUT_RING + 4)) };
        self.w(ORJR, 1);
        Ok(status)
    }

    /// Instantiate the deterministic generator behind the entropy
    /// source, which is what makes the whole thing usable.
    ///
    /// The entropy delay is the one knob that matters: the source has to
    /// satisfy its own statistical checks before a reseed completes, and
    /// sampling the oscillator further apart is what gets it there. The
    /// reference driver starts at the manual's default and doubles.
    pub fn rng_instantiate(&self, trng: &CaamRng) -> Result<(), Status> {
        self.init().map_err(Status::Ring)?;
        let mut ent_delay = ENT_DELAY;
        let mut last = 0;
        while ent_delay <= ENT_DELAY_MAX {
            trng.configure(ent_delay);
            // With and then without prediction resistance. Asking for it
            // makes the generator reseed from the entropy source rather
            // than run on from what it has, which is what anyone wants;
            // but a part that cannot do it is entitled to refuse, and
            // the reference driver only asks where the part advertises
            // support. Rather than read that advertisement and trust it,
            // ask for the better one and accept the other.
            for pr in [OP_ALG_PR_ON, 0] {
                let desc = [
                    CMD_DESC_HDR | HDR_ONE | 2,
                    CMD_OPERATION
                        | OP_TYPE_CLASS1_ALG
                        | OP_ALG_ALGSEL_RNG
                        | OP_ALG_AS_INIT
                        | pr,
                ];
                match self.run(&desc).map_err(Status::Ring)? {
                    0 => return Ok(()),
                    s => last = s,
                }
            }
            // Both refused. The remaining remedy in the reference
            // driver is to sample the oscillator further apart.
            ent_delay *= 2;
        }
        Err(Status::Job(last))
    }

    /// Fill `out` with random bytes, in rounds of [`DATA_LEN`].
    pub fn rng_fill(&self, out: &mut [u8]) -> Result<(), Status> {
        let mut off = 0;
        while off < out.len() {
            let n = DATA_LEN.min(out.len() - off);
            let desc = [
                CMD_DESC_HDR | HDR_ONE | 4,
                CMD_OPERATION | OP_TYPE_CLASS1_ALG | OP_ALG_ALGSEL_RNG | OP_ALG_PR_ON,
                CMD_FIFO_STORE | FIFOST_TYPE_RNGSTORE | n as u32,
                (self.ram + OFF_DATA) as u32,
            ];
            match self.run(&desc).map_err(Status::Ring)? {
                0 => {}
                s => return Err(Status::Job(s)),
            }
            // SAFETY: the engine has finished writing this buffer.
            unsafe {
                let src = (self.ram + OFF_DATA) as *const u8;
                for i in 0..n {
                    out[off + i] = read_volatile(src.add(i));
                }
            }
            off += n;
        }
        Ok(())
    }

    /// The generator's status word, which names the instantiated
    /// handles. Zero means none, which is what this whole exercise is
    /// about changing.
    pub fn rdsta(&self, trng: &CaamRng) -> u32 {
        trng.rdsta()
    }

    /// `(present, version)` for the random number unit, out of the
    /// engine's own inventory of what it was built with. A refusal from
    /// a unit the engine says it does not have would mean something
    /// quite different from a refusal from one it does.
    pub fn rng_inventory(caam_base: usize) -> (u32, u32) {
        // SAFETY: two read-only identification registers of the block.
        unsafe {
            let num = read_volatile((caam_base + CHANUM_LS) as *const u32);
            let vid = read_volatile((caam_base + CHAVID_LS) as *const u32);
            ((num >> 16) & 0xf, (vid >> 16) & 0xf)
        }
    }
}
