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

// ---- the vector engines ----------------------------------------------------
//
// The matrix, transform and filter engines read and write buffers the
// caller points them at, and use a workspace of their own on the way.
// That is memory the block writes behind the core's back, so it is
// claimed from the kernel's region table before the engines are
// enabled: if anything else already operates in that span, the call
// fails and names the holder rather than corrupting it. This is also
// the mechanism a part that ALIASES a bank into the block needs (the
// LPC55S69 takes over SRAM4 when these engines run); such a part
// claims the bank here too, and the same check covers it.

/// Which engine the `CONTROL` register addresses.
const MACHINE_MATRIX: u32 = 1;

/// The matrix engine's operations.
const MTX_MULT: u32 = 2;
const MTX_ADD: u32 = 3;

/// Every operand and result in `f32`, computed in `f32`: the format
/// registers take `prescale << 8 | external << 4 | internal`, and 2 is
/// the floating-point code in both fields.
const FORMAT_F32: u32 = (2 << 4) | 2;

const OUTBASE: usize = 0x0;
const OUTFORMAT: usize = 0x4;
const TMPBASE: usize = 0x8;
const TMPFORMAT: usize = 0xC;
const INABASE: usize = 0x10;
const INAFORMAT: usize = 0x14;
const INBBASE: usize = 0x18;
const INBFORMAT: usize = 0x1C;
const LENGTH: usize = 0x104;

/// Why an engine could not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The buffers do not match the dimensions asked for.
    Dimensions,
    /// The block did not finish in the time allowed.
    Timeout,
    /// The block flagged overflow, a NaN or an underflow.
    Arithmetic,
}

/// The vector engines, held open with a workspace claimed for them.
///
/// Dropping this gives the workspace back, so the next holder of that
/// span is not refused by a block nobody is using any more.
pub struct Engines {
    pq: PowerQuad,
    tmp: usize,
    tmp_len: usize,
    /// What the block took over, to give back on drop.
    taken: [(usize, usize); MAX_TAKES],
    takes: usize,
}

/// A part aliases at most a couple of banks into this block.
const MAX_TAKES: usize = 4;

impl PowerQuad {
    /// Enable the vector engines.
    ///
    /// `tmp` is the workspace the caller LENDS the block: an ordinary
    /// buffer, exclusive by its own borrow, which needs no claim and
    /// may sit in the image's RAM like any other static.
    ///
    /// `takes` is what the BLOCK TAKES OVER while its engines run, for
    /// the parts where enabling it aliases memory into itself and
    /// whatever the linker put there is gone: the LPC55S69 does this
    /// with SRAM4. Each span is claimed from the kernel, and `Err`
    /// carries what already operates in it, which is the useful half
    /// of the answer: a caller can say "the cross-core ring holds it"
    /// instead of "busy". Empty on a part that takes nothing.
    pub fn engines(
        &self,
        tmp: &'static mut [u32],
        takes: &[(usize, usize)],
        owner: &'static str,
    ) -> Result<Engines, thyra_kernel::mem::Conflict> {
        let base = tmp.as_ptr() as usize;
        let len = core::mem::size_of_val(tmp);
        for (i, &(b, l)) in takes.iter().enumerate() {
            if let Err(c) = thyra_kernel::mem::claim(b, l, owner) {
                // Back out the ones already taken, or a refusal would
                // leave the block half enabled in the region table.
                for &(done, _) in &takes[..i] {
                    thyra_kernel::mem::release(done);
                }
                return Err(c);
            }
        }
        self.init();
        // Every port float, and the workspace where the caller put it
        // rather than at the default the manual gives, which on some
        // parts is a private RAM this one does not have.
        for f in [OUTFORMAT, TMPFORMAT, INAFORMAT, INBFORMAT] {
            self.set(f, FORMAT_F32);
        }
        self.set(TMPBASE, base as u32);
        let mut taken = [(0usize, 0usize); MAX_TAKES];
        for (slot, src) in taken.iter_mut().zip(takes) {
            *slot = *src;
        }
        Ok(Engines { pq: *self, tmp: base, tmp_len: len, taken, takes: takes.len().min(MAX_TAKES) })
    }
}

impl Engines {
    /// The workspace this holds, as the region table sees it.
    pub fn workspace(&self) -> (usize, usize) {
        (self.tmp, self.tmp_len)
    }

    /// Run one operation and wait for it, then report what the block
    /// says about the arithmetic.
    fn run(&self, machine: u32, opcode: u32) -> Result<(), Error> {
        self.pq.clear_errors();
        self.pq.set(CONTROL, (machine << 4) | opcode);
        // Bounded: a block that never clears busy must not take the
        // caller with it. The longest operation here is a few thousand
        // cycles, so this is orders of margin.
        for _ in 0..1_000_000u32 {
            if !self.pq.busy() {
                return if self.pq.errors().any() { Err(Error::Arithmetic) } else { Ok(()) };
            }
        }
        Err(Error::Timeout)
    }

    fn matrix(
        &self,
        opcode: u32,
        a: &[f32],
        b: &[f32],
        out: &mut [f32],
        rows_a: usize,
        cols_a: usize,
        cols_b: usize,
    ) -> Result<(), Error> {
        if a.len() != rows_a * cols_a || b.len() != cols_a * cols_b || out.len() != rows_a * cols_b {
            return Err(Error::Dimensions);
        }
        self.pq.set(OUTBASE, out.as_ptr() as u32);
        self.pq.set(INABASE, a.as_ptr() as u32);
        self.pq.set(INBBASE, b.as_ptr() as u32);
        // The three dimensions, a byte each, as the block packs them.
        self.pq
            .set(LENGTH, (rows_a as u32) | ((cols_a as u32) << 8) | ((cols_b as u32) << 16));
        self.run(MACHINE_MATRIX, opcode)
    }

    /// `out = a * b`, with `a` being `rows_a` by `cols_a` and `b`
    /// being `cols_a` by `cols_b`, all row-major.
    pub fn matrix_mult(
        &self,
        a: &[f32],
        b: &[f32],
        out: &mut [f32],
        rows_a: usize,
        cols_a: usize,
        cols_b: usize,
    ) -> Result<(), Error> {
        self.matrix(MTX_MULT, a, b, out, rows_a, cols_a, cols_b)
    }

    /// `out = a + b`, element by element, on `rows` by `cols` matrices.
    pub fn matrix_add(
        &self,
        a: &[f32],
        b: &[f32],
        out: &mut [f32],
        rows: usize,
        cols: usize,
    ) -> Result<(), Error> {
        self.matrix(MTX_ADD, a, b, out, rows, cols, cols)
    }
}

impl Drop for Engines {
    fn drop(&mut self) {
        for &(base, _) in &self.taken[..self.takes] {
            thyra_kernel::mem::release(base);
        }
    }
}
