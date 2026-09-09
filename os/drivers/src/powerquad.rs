//! The PowerQUAD, NXP's DSP accelerator, as it appears on both the
//! LPC55S69 and the MCXN947. One block, two ways in:
//!
//! - **The coprocessor path**, which this file covers: scalar
//!   transcendentals (square root, reciprocal, logarithm, exponential,
//!   sine, cosine, division) issued as ARM coprocessor instructions on
//!   CP0. The core stalls until the answer is ready and reads it back
//!   with `MRC`, so there is no polling, no interrupt, and above all no
//!   memory: the operand goes in a register and the result comes out of
//!   one. That is why this is the first part written. The LPC55S69's
//!   manual warns that the block claims a whole SRAM bank when its
//!   vector engines are enabled, and nothing here goes near that.
//! - **The MMIO path** (base in the board tree, `CONTROL` at +0x100):
//!   the matrix, transform and filter engines, which read and write
//!   buffers the caller points them at. Not written yet; the memory
//!   question above has to be settled on each part first.
//!
//! Register and opcode facts are from NXP's `fsl_powerquad.h` and the
//! `POWERQUAD_Type` layout in the part headers, which agree across the
//! two families. Nothing here is silicon-verified until a board README
//! says so.
//!
//! Floats cross this interface as their bit patterns, so the driver
//! works whether or not the image has an FPU: the block does the
//! arithmetic and the core only moves words.

use core::ptr::{read_volatile, write_volatile};

/// `CPACR`, the coprocessor access control register (ARMv7-M and
/// ARMv8-M alike). Two bits per coprocessor; 0b11 is full access.
const CPACR: usize = 0xE000_ED88;
/// CP0 is the PowerQUAD's. CP1 is written beside it because NXP's own
/// startup does, and harmlessly: on the MCXN947 that field is not
/// implemented and reads back zero however it is written (MEASURED),
/// so only CP0 is ever checked.
const CPACR_CP0: u32 = 0b11 << 0;
const CPACR_CP1: u32 = 0b11 << 2;

// Which engine a coprocessor instruction addresses, in the `CRm` field
// of the transfer NXP's driver issues. Only the coprocessor engine
// (0) is reachable this way; the others are driven through MMIO.

// The `opc2` field groups the scalar operations: "0" is the
// transcendental set, "1" the trigonometric one. They are written as
// literal text below because the assembler needs them in the
// instruction, not in a register.

/// Which result register holds the answer: the block computes into two,
/// and each operation leaves its result in one of them (NXP's
/// `_pq_readMult0` and `_pq_readAdd0`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Result0 {
    Mult,
    Add,
}

/// Open CP0 and CP1 to this core. Without it every coprocessor
/// instruction below takes a UsageFault instead of an answer, which
/// is the first thing to check when the block "does nothing".
#[cfg(target_arch = "arm")]
pub fn enable_coprocessor() {
    // SAFETY: an architectural register of the running core, written
    // once before any coprocessor instruction is issued.
    unsafe {
        let v = read_volatile(CPACR as *const u32);
        write_volatile(CPACR as *mut u32, v | CPACR_CP0 | CPACR_CP1);
        // The access rights must be in force before the next
        // instruction is fetched, or the first operation faults.
        core::arch::asm!("dsb sy", "isb sy", options(nostack, preserves_flags));
    }
}

/// No coprocessor to open here: this crate is built for every target
/// in the tree, and `CPACR` is a Cortex-M register.
#[cfg(not(target_arch = "arm"))]
pub fn enable_coprocessor() {}

/// Whether CP0 is open, as `CPACR` reads. The ROM hands the core over
/// with the whole register zero, so this is false until
/// [`enable_coprocessor`] has run (MEASURED on the FRDM-MCXN947).
pub fn coprocessor_enabled() -> bool {
    cpacr() & CPACR_CP0 == CPACR_CP0
}

/// `CPACR` as it stands, for a status line that would rather show the
/// register than an opinion about it.
#[cfg(target_arch = "arm")]
pub fn cpacr() -> u32 {
    // SAFETY: an architectural register of the running core.
    unsafe { read_volatile(CPACR as *const u32) }
}

/// No such register on this architecture (see `enable_coprocessor`).
#[cfg(not(target_arch = "arm"))]
pub fn cpacr() -> u32 {
    0
}

/// One scalar operation: send the operand, read the answer back.
///
/// The opcode fields have to be literal text in the instruction, so
/// each operation expands the pair it needs rather than passing them
/// as values.
macro_rules! scalar {
    ($op:literal, $group:expr, $read:expr, $x:expr) => {{
        let bits: u32 = $x;
        let out: u32;
        // SAFETY: CP0 is open (see `enable_coprocessor`); the
        // instruction transfers one word each way and touches no
        // memory, so it has no effect this function does not return.
        unsafe {
            core::arch::asm!(
                concat!("mcr p0, ", $op, ", {v}, c0, c0, ", $group),
                v = in(reg) bits,
                options(nostack, preserves_flags),
            );
            match $read {
                Result0::Mult => core::arch::asm!(
                    "mrc p0, 0, {v}, c0, c0, 0",
                    v = out(reg) out,
                    options(nostack, preserves_flags),
                ),
                Result0::Add => core::arch::asm!(
                    "mrc p0, 1, {v}, c0, c0, 0",
                    v = out(reg) out,
                    options(nostack, preserves_flags),
                ),
            }
        }
        out
    }};
}

/// The scalar engine, `f32` in and `f32` out.
///
/// Every one of these is a single instruction plus a read, so a call
/// costs the block's own latency and nothing else. The block is not
/// promised to be correctly rounded: NXP documents these as
/// accelerated approximations, and the board's `pq` command is what
/// says how close they land.
macro_rules! scalar_fn {
    ($(#[$doc:meta])* $name:ident, $op:literal, $group:expr, $read:expr) => {
        $(#[$doc])*
        #[cfg(target_arch = "arm")]
        pub fn $name(x: f32) -> f32 {
            f32::from_bits(scalar!($op, $group, $read, x.to_bits()))
        }

        /// Not this architecture's coprocessor: the drivers crate is
        /// built for every target in the tree, and only a Cortex-M
        /// with a PowerQUAD can issue the instruction.
        $(#[$doc])*
        #[cfg(not(target_arch = "arm"))]
        pub fn $name(_x: f32) -> f32 {
            f32::NAN
        }
    };
}

scalar_fn!(
    /// Square root.
    sqrt, "2", "0", Result0::Mult
);
scalar_fn!(
    /// Reciprocal, 1 over x.
    inv, "0", "0", Result0::Mult
);
scalar_fn!(
    /// Reciprocal square root, 1 over the square root of x.
    invsqrt, "3", "0", Result0::Mult
);
scalar_fn!(
    /// Natural logarithm.
    ln, "1", "0", Result0::Add
);
scalar_fn!(
    /// e to the x.
    etox, "4", "0", Result0::Mult
);
scalar_fn!(
    /// e to the minus x.
    etonx, "5", "0", Result0::Mult
);
scalar_fn!(
    /// Sine of an angle in radians.
    sin, "0", "1", Result0::Add
);
scalar_fn!(
    /// Cosine of an angle in radians.
    cos, "1", "1", Result0::Add
);

/// Division: `num / den`, the one operation taking two operands, so it
/// goes over the two-register transfer with the divisor in the low half
/// (NXP's `_pq_div0`).
#[cfg(target_arch = "arm")]
pub fn div(num: f32, den: f32) -> f32 {
    let (lo, hi) = (den.to_bits(), num.to_bits());
    let out: u32;
    // SAFETY: as `scalar!`; a two-word transfer to the same engine.
    unsafe {
        core::arch::asm!(
            "mcrr p0, 0, {lo}, {hi}, c6",
            lo = in(reg) lo,
            hi = in(reg) hi,
            options(nostack, preserves_flags),
        );
        core::arch::asm!(
            "mrc p0, 0, {v}, c0, c0, 0",
            v = out(reg) out,
            options(nostack, preserves_flags),
        );
    }
    f32::from_bits(out)
}

/// Not this architecture's coprocessor (see the scalar functions).
#[cfg(not(target_arch = "arm"))]
pub fn div(_num: f32, _den: f32) -> f32 {
    f32::NAN
}

// ---- the block's own registers ---------------------------------------------
// Only what says whether it is there and what it is doing; the engines
// that use these wait for the memory question.

const CONTROL: usize = 0x100;
const ERRSTAT: usize = 0x18C;
const INTREN: usize = 0x190;
const EVENTEN: usize = 0x194;

/// `CONTROL` bit 31 while an engine is running.
const CONTROL_BUSY: u32 = 1 << 31;

/// The block at the address the board tree gives.
#[derive(Clone, Copy)]
pub struct PowerQuad {
    base: usize,
}

/// What `ERRSTAT` reports, bit by bit (NXP's `PQ_ERRSTAT_*`).
#[derive(Clone, Copy, Default)]
pub struct Errors {
    pub overflow: bool,
    pub nan: bool,
    pub fixed_overflow: bool,
    pub underflow: bool,
}

impl Errors {
    pub fn any(&self) -> bool {
        self.overflow || self.nan || self.fixed_overflow || self.underflow
    }
}

impl PowerQuad {
    /// # Safety
    /// `base` must be this part's PowerQUAD, and its clock and reset
    /// must already be dealt with by the chip's own SYSCON.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn reg(&self, off: usize) -> u32 {
        // SAFETY: the base came from the board tree.
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn set(&self, off: usize, v: u32) {
        // SAFETY: as above.
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// Open the coprocessor and quiet the block's interrupts: nothing
    /// here waits on one, and a stale enable from a previous image
    /// would fire into a handler that does not exist.
    pub fn init(&self) {
        enable_coprocessor();
        self.set(INTREN, 0);
        self.set(EVENTEN, 0);
        self.clear_errors();
    }

    /// True while an engine is running. The scalar operations stall the
    /// core instead, so this only moves once the vector engines are
    /// written.
    pub fn busy(&self) -> bool {
        self.reg(CONTROL) & CONTROL_BUSY != 0
    }

    pub fn errors(&self) -> Errors {
        let s = self.reg(ERRSTAT);
        Errors {
            overflow: s & (1 << 0) != 0,
            nan: s & (1 << 1) != 0,
            fixed_overflow: s & (1 << 2) != 0,
            underflow: s & (1 << 3) != 0,
        }
    }

    /// The status bits are write-one-to-clear.
    pub fn clear_errors(&self) {
        self.set(ERRSTAT, 0xF);
    }

    pub fn control(&self) -> u32 {
        self.reg(CONTROL)
    }
}
