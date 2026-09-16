//! The eIQ Neutron N1-16 neural accelerator (target `mcxn94x`, internal
//! `n010c`): a Neutron-C part, so the Cortex-M33 is its controller.
//! What the block is for, in this board's measured numbers, is in
//! `npu.md` beside this file. It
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
//! **The physical map, from the oracle run (FRDM, 2026-09-16).** NXP's
//! runtime was run with this window read-only in the MPU and every
//! store it made was trapped, logged and emulated (`mmio_trace`), 159
//! writes for a 12-job convolution. Matched by value against the
//! compiler's sequencer dump, every logical register has a physical
//! word: the control registers and the canvas set sit at `N*4` (the
//! canvas ones are write-only, which is why a read-back scan missed
//! them), but the four base pointers the sequencer numbers 131 to 134
//! are words 3 to 6, DATABASE (192) is +0x100 and RESBASE (224) is
//! +0x180. The kick is register 0 written with 0xF; the runtime never
//! touches +0x4c, nor the sequencer's 22 and 254 (it polls instead),
//! and writes +0x40 with 2 once before a run. [`physical`] holds the
//! map, and [`run_program`] replays a compiler program through it.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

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

/// The status word (register 0, +0x000) as it reads. Writing it is the
/// kick; while the job runs the kick bits read back, and they clear
/// when it is done. Bit 31 is an error flag (a job kicked with a bad
/// configuration leaves 0x8000000b), not a done bit: a clean job leaves
/// the word at 0. Verified on the board 2026-09-16, the hard way.
pub const STATUS: u16 = 0;
/// The error flag in `STATUS`.
pub const STATUS_ERROR: u32 = 0x8000_0000;
/// The busy bits in `STATUS`: the kick value, until the job finishes.
pub const STATUS_BUSY: u32 = 0x0000_000F;
/// Word +0x40: the runtime writes 2 here once before a run (the
/// sequencer program ends with 0x82 in the same logical register, so
/// bit 7 reads as "sequencer mode" and 2 as the CPU-driven one).
pub const MODE: u16 = 16;
pub const MODE_CPU: u32 = 2;
/// Bit 0 of the mode word raises the block's interrupt line when a job
/// completes (found by probing the word's bits on the board, 16
/// September 2026: with it set the line fires at every job's end, the
/// status word already reading done; with any other bit, never).
pub const MODE_IRQ: u32 = 1;

/// The physical word index of a sequencer (logical) register, or None
/// for the ones the runtime never writes (22 and 254 are sequencer-side
/// bookkeeping; the M33 polls for completion instead).
pub const fn physical(logical: u16) -> Option<u16> {
    match logical {
        0..=2 | 7..=12 | 15..=18 | 40..=47 => Some(logical),
        131 => Some(3),
        132 => Some(4),
        133 => Some(5),
        134 => Some(6),
        192 => Some(64),
        224 => Some(96),
        _ => None,
    }
}

/// Where the relocatable regions really live in memory. The compiler
/// emits base-register values as `region_placeholder | offset`, with
/// the region in the high nibble; the runtime adds the real base. A
/// one-layer program uses the first three; a multi-layer program keeps
/// its intermediate activations in the scratch region, whose size the
/// compiler's standard dump reports as `scratchSize`.
#[derive(Clone, Copy)]
pub struct Regions {
    /// Input activations (placeholder high nibble 0x0).
    pub input: u32,
    /// Constants: weights, bias, scale, shift (placeholder 0x1).
    pub consts: u32,
    /// Results (placeholder 0x2).
    pub result: u32,
    /// Intermediate activations (placeholder 0x3).
    pub scratch: u32,
    /// Placeholder 0x4, seen once so far: the scale base of a fully
    /// connected layer's job, at offset 0. The block's output is the
    /// same whether it is relocated into the constants or left as the
    /// compiler wrote it (0 here leaves it), so it is not read for
    /// that program.
    pub fourth: u32,
}

impl Regions {
    /// The three regions a one-layer program needs; no scratch.
    pub const fn new(input: u32, consts: u32, result: u32) -> Self {
        Regions { input, consts, result, scratch: 0, fourth: 0 }
    }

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
            0x3 => self.scratch.wrapping_add(offset),
            0x4 if self.fourth != 0 => self.fourth.wrapping_add(offset),
            _ => val,
        }
    }
}

// ---- the block's interrupt line -------------------------------------------

/// The block's interrupt line in the NVIC (the reference manual's
/// vector table; the vendor runtime never enables it and polls).
pub const IRQ: usize = 97;
const NVIC_ISER: usize = 0xE000_E100;
const NVIC_ICER: usize = 0xE000_E180;

/// Released by the handler when the line fires.
static DONE: thyra_kernel::sync::Semaphore = thyra_kernel::sync::Semaphore::new(0);
static IRQ_COUNT: AtomicU32 = AtomicU32::new(0);
/// The status word as the handler saw it, for the record.
static IRQ_STATUS: AtomicU32 = AtomicU32::new(0);

fn irq_handler() {
    IRQ_STATUS.store(read_reg(0), Ordering::Relaxed);
    IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    // Mask the line until the next job arms it again: what acknowledges
    // the block is not yet known, and a level that stays up must not
    // storm the core.
    unsafe { write_volatile((NVIC_ICER + 4 * (IRQ / 32)) as *mut u32, 1 << (IRQ % 32)) };
    DONE.release();
}

/// Bind the handler to the line and switch `run_program` to waiting
/// for it: each job's completion wakes the thread through a semaphore
/// instead of being polled for. Call once, from a thread.
pub fn irq_install() {
    thyra_kernel::irq::register(IRQ, irq_handler);
    IRQ_MODE.store(true, Ordering::Release);
}

/// Unmask the line, so the next completion can wake a waiter.
fn irq_arm() {
    unsafe { write_volatile((NVIC_ISER + 4 * (IRQ / 32)) as *mut u32, 1 << (IRQ % 32)) };
}

/// Wait for the running job by interrupt: arm the line and sleep on the
/// semaphore until the handler releases it, then confirm with the
/// status word (a stale or early wake just waits again). Falls back to
/// polling when no interrupt comes within two ticks, so a job that
/// completed between the kick and the arm is never missed. Same
/// contract as `wait_done`; the count it returns is wakes, not polls.
fn wait_done_irq(timeout: u32, status: &mut u32) -> Option<u32> {
    let mut wakes = 0;
    for _ in 0..3 {
        irq_arm();
        let woke = DONE.acquire_timeout(2);
        *status = read_reg(STATUS);
        if *status & STATUS_BUSY == 0 {
            return Some(wakes);
        }
        if !woke {
            break;
        }
        wakes += 1;
    }
    wait_done(timeout, status)
}

/// True once `irq_install` ran: jobs then complete by interrupt and the
/// waiting thread sleeps instead of polling.
static IRQ_MODE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// How often the line fired, and the status word it saw last.
pub fn irq_stats() -> (u32, u32) {
    (IRQ_COUNT.load(Ordering::Relaxed), IRQ_STATUS.load(Ordering::Relaxed))
}

#[inline]
pub fn write_reg(reg: u16, val: u32) {
    unsafe { write_volatile((BASE + reg as usize * 4) as *mut u32, val) }
}

#[inline]
pub fn read_reg(reg: u16) -> u32 {
    unsafe { read_volatile((BASE + reg as usize * 4) as *const u32) }
}

/// What `run_program` found out.
#[derive(Clone, Copy, Debug)]
pub struct Run {
    pub jobs: u32,
    /// Status word after the last job: 0 when clean, bit 31 on error.
    pub status: u32,
    /// The job that timed out, if one did.
    pub timed_out: Option<u32>,
    /// Logical registers the program used that have no physical home.
    pub unmapped: u32,
    /// The most polls any one job was seen busy for: evidence that the
    /// status word really reflects the block running.
    pub busy_polls_max: u32,
}

/// Replay a compiler program: the `(logical register, value)` stream
/// its sequencer dump lists, encoded as `u16 reg, u16 pad, u32 value`
/// per entry. Each logical register 0 write is a kick; the driver kicks
/// and then polls the status word for bit 31 before going on. Base
/// pointers are relocated into `regions`. No NXP code runs: this is the
/// block driven by ThyraOS alone.
pub fn run_program(program: &[u8], regions: &Regions, timeout: u32) -> Run {
    let mut run = Run { jobs: 0, status: 0, timed_out: None, unmapped: 0, busy_polls_max: 0 };
    let irq = IRQ_MODE.load(Ordering::Acquire);
    write_reg(MODE, if irq { MODE_CPU | MODE_IRQ } else { MODE_CPU });
    // Forget releases from before this program.
    while DONE.try_acquire() {}
    run_stream(program, regions, timeout, &mut run, false);
    run
}

/// Replay a physical write log verbatim: `u16 byte offset, u16 pad,
/// u32 value` per entry, exactly as the MMIO trace recorded NXP's
/// runtime doing it, with only the six pointer words relocated from the
/// traced image's buffers (`old`) into `regions`. This is the ground
/// truth replay: if it runs, the map and the values are right and any
/// difference from `run_program` is ordering or handshake.
pub fn run_trace(trace: &[u8], old: &Regions, regions: &Regions, timeout: u32) -> Run {
    let mut run = Run { jobs: 0, status: 0, timed_out: None, unmapped: 0, busy_polls_max: 0 };
    let relocate = |off: u16, v: u32| -> u32 {
        match off {
            0x00c | 0x010 | 0x018 => v.wrapping_sub(old.consts).wrapping_add(regions.consts),
            0x014 if v != 0 => v.wrapping_sub(old.consts).wrapping_add(regions.consts),
            0x100 => v.wrapping_sub(old.input).wrapping_add(regions.input),
            0x180 => v.wrapping_sub(old.result).wrapping_add(regions.result),
            _ => v,
        }
    };
    for entry in trace.chunks_exact(8) {
        let off = u16::from_le_bytes([entry[0], entry[1]]);
        let val = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
        if off == 0 {
            write_reg(CTRL, val);
            run.jobs += 1;
            match wait_done(timeout, &mut run.status) {
                Some(busy) => run.busy_polls_max = run.busy_polls_max.max(busy),
                None => {
                    run.timed_out = Some(run.jobs);
                    return run;
                }
            }
            if run.status & STATUS_ERROR != 0 {
                return run;
            }
            continue;
        }
        unsafe { write_volatile((BASE + off as usize) as *mut u32, relocate(off, val)) };
    }
    run
}

/// Wait for a kicked job: until the busy bits clear. Returns the polls
/// spent busy, or None on timeout. `status` holds the last value read,
/// so the caller can check `STATUS_ERROR` afterwards.
fn wait_done(timeout: u32, status: &mut u32) -> Option<u32> {
    for i in 0..timeout {
        *status = read_reg(STATUS);
        if *status & STATUS_BUSY == 0 {
            return Some(i);
        }
    }
    None
}

fn run_stream(program: &[u8], regions: &Regions, timeout: u32, run: &mut Run, _physical: bool) {
    let by_irq = IRQ_MODE.load(Ordering::Acquire);
    for entry in program.chunks_exact(8) {
        let reg = u16::from_le_bytes([entry[0], entry[1]]);
        let val = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
        if reg == 0 {
            write_reg(CTRL, val);
            run.jobs += 1;
            let waited = if by_irq { wait_done_irq(timeout, &mut run.status) } else { wait_done(timeout, &mut run.status) };
            match waited {
                Some(busy) => run.busy_polls_max = run.busy_polls_max.max(busy),
                None => {
                    run.timed_out = Some(run.jobs);
                    return;
                }
            }
            if run.status & STATUS_ERROR != 0 {
                return;
            }
            continue;
        }
        match physical(reg) {
            Some(p) => {
                // SHIFTBASE (133) written as 0 means "no shift table", not
                // "input + 0": the runtime wrote the literal 0 there.
                let pointer = matches!(reg, 131 | 132 | 134 | 192 | 224) || (reg == 133 && val != 0);
                let v = if pointer { regions.relocate(val) } else { val };
                write_reg(p, v);
            }
            None if matches!(reg, 22 | 254 | 255) => {}
            None => run.unmapped += 1,
        }
    }
}

/// The block's fixed identity word, for a liveness check: reads
/// 0x21040733 on this silicon when clocked and out of reset.
pub fn identity() -> u32 {
    read_reg(IDENT)
}
