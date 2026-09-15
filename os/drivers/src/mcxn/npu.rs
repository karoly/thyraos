//! The eIQ Neutron N1-16 neural accelerator (target `mcxn94x`, internal
//! `n010c`): a Neutron-C part, so the Cortex-M33 is its controller. It
//! has no published register map; this driver is built from what NXP's
//! own eIQ Neutron compiler prints in sequencer mode, the exact
//! `(register, value)` writes the hardware performs for a layer, read
//! off a converted one-layer convolution (see
//! `docs/MCXN947/npu-register-recipe.md`). Every claim a driver like
//! this makes is a bet until the board answers. The bet here was that
//! `regAddr N` is the 32-bit word at byte offset `N * 4`; the board
//! confirmed it for the control registers and refuted it for the
//! trigger and the base registers, as the note below records.
//!
//! What the compiler emits per layer is a program of jobs. Each job
//! writes the registers that changed since the previous job, writes
//! its logical register 0 to kick, and the hardware runs one tile. The
//! base registers carry a relocatable address: the high nibble names a
//! region (input, constants, result) that the compiler left as a
//! placeholder, and the runtime replaces it with a real buffer.
//!
//! **Verified on the FRDM 2026-09-15, and it changes the plan.** The
//! sequencer's logical register numbers are NOT the M33's memory-mapped
//! layout. The control registers (1 to 18) do line up at `N*4`, but the
//! trigger does not: the sequencer kicks with its logical register 0,
//! while from the M33 register 0 is a read-only status word and the
//! trigger is the word at +0x4c (register 19). Writing this recipe's
//! register values at `N*4` and triggering at +0x4c makes the block run
//! and report done (status +0x000 reads 0x8000000b: bit 31 done, the
//! low bits error flags) but compute nothing, because the base and
//! canvas registers are not at `N*4` either. So the M33 cannot drive a
//! layer by replaying sequencer addresses; it needs the physical
//! register map, which the MPU-trap oracle run (log NXP's
//! `Conv2DStandardV1` kernel touching the no-access window) gives
//! directly. The relocation and replay machinery below stand; the
//! address each register lives at is the one thing still to learn.

use core::ptr::{read_volatile, write_volatile};

/// The register file: 256 words, the block's 4 KiB slot.
pub const BASE: usize = 0x400B_E000;

// Register indices, named as the compiler's sequencer dump names them.
pub const CTRL: u16 = 0; // write to kick; reads the status
pub const FORMAT: u16 = 1;
pub const LENGTH: u16 = 2;
pub const RELUCTRL: u16 = 7;
pub const DEQUANT: u16 = 8;
pub const BATCH: u16 = 9;
pub const RESCTRL: u16 = 10;
pub const RES_Y: u16 = 11;
pub const RES_X: u16 = 12;
pub const FLUSH: u16 = 15;
pub const WEIGHTCTRL: u16 = 17;
pub const CIRCADDR: u16 = 18;
pub const CANVAS_SIZE: u16 = 40;
pub const CANVAS_SECONDARY_READ: u16 = 47;
pub const WEIGHTBASE: u16 = 131;
pub const BIASBASE: u16 = 132;
pub const SHIFTBASE: u16 = 133;
pub const SCALEBASE: u16 = 134;
pub const DATABASE: u16 = 192;
pub const RESBASE: u16 = 224;
pub const SYNC: u16 = 254;
pub const IDENT: u16 = 255; // the read-only 0x21040733 at +0x3fc

/// The kick value the compiler writes to its logical `CTRL` to start a
/// job (0xF for a standard convolution tile; the padded-input variant
/// used 0x7). Not used from the M33: see `TRIGGER`.
pub const KICK: u32 = 0x0000_000F;

/// The memory-mapped trigger (register 19, +0x4c): writing it starts a
/// job. Verified on the board; the sequencer's logical register 0 does
/// not trigger from the M33.
pub const TRIGGER: u16 = 19;

/// The memory-mapped status word (register 0, +0x000): bit 31 is set
/// when a job finishes, the low bits carry error flags. Read-only.
pub const STATUS: u16 = 0;
/// The done bit in `STATUS`.
pub const STATUS_DONE: u32 = 0x8000_0000;

/// A single register write in a job.
#[derive(Clone, Copy)]
pub struct Write {
    pub reg: u16,
    pub val: u32,
}

/// Where the three relocatable regions really live in memory. The
/// compiler emits base-register values as `region_placeholder | offset`,
/// with the region in the high nibble; the runtime adds the real base.
#[derive(Clone, Copy)]
pub struct Regions {
    /// Input activations (placeholder high nibble 0x0).
    pub input: u32,
    /// Constants: weights, bias, scale, shift (placeholder 0x1).
    pub consts: u32,
    /// Results (placeholder 0x2).
    pub result: u32,
}

impl Regions {
    /// Relocate a base-register value: strip the placeholder region and
    /// add the real buffer for it. A value with no known region is left
    /// as it is, so a control register that happens to reach this path
    /// is unharmed.
    pub fn relocate(&self, val: u32) -> u32 {
        let offset = val & 0x0FFF_FFFF;
        match val >> 28 {
            0x0 => self.input.wrapping_add(offset),
            0x1 => self.consts.wrapping_add(offset),
            0x2 => self.result.wrapping_add(offset),
            _ => val,
        }
    }
}

/// True for the base registers whose value is a relocatable address.
fn is_base(reg: u16) -> bool {
    matches!(reg, WEIGHTBASE | BIASBASE | SHIFTBASE | SCALEBASE | DATABASE | RESBASE)
}

#[inline]
pub fn write_reg(reg: u16, val: u32) {
    unsafe { write_volatile((BASE + reg as usize * 4) as *mut u32, val) }
}

#[inline]
pub fn read_reg(reg: u16) -> u32 {
    unsafe { read_volatile((BASE + reg as usize * 4) as *const u32) }
}

/// Run one job: apply its register writes (relocating the base
/// registers), trigger at +0x4c, and wait for `STATUS` bit 31. Returns
/// the number of poll iterations spent waiting, or `None` if the done
/// bit never set within `timeout` polls. Both the trigger and the done
/// bit are board-verified; where each configuration register physically
/// lives is not, so a job that finishes may still have computed nothing
/// until the register map is known.
pub fn run_job(writes: &[Write], regions: &Regions, timeout: u32) -> Option<u32> {
    for w in writes {
        let val = if is_base(w.reg) { regions.relocate(w.val) } else { w.val };
        write_reg(w.reg, val);
    }
    write_reg(TRIGGER, 1);
    for i in 0..timeout {
        if read_reg(STATUS) & STATUS_DONE != 0 {
            return Some(i);
        }
    }
    None
}

/// The block's fixed identity word, for a liveness check: reads
/// 0x21040733 on this silicon when clocked and out of reset.
pub fn identity() -> u32 {
    read_reg(IDENT)
}
