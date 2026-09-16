//! The demo's model on the accelerator: the compiler's sequencer
//! program replayed through the OS's own driver, with the block's
//! regions in buffers this crate owns. The blobs in `../model` are the
//! compiler's output for `tools/neutron/train_vib.py`'s network (three
//! strided convolutions, a global average, a fully connected head over
//! a 960 by 1 window), regenerated as `tools/neutron/README.md` says.
//!
//! `check` is phase 2's proof: 64 held-out windows through the block,
//! against the converter's own int8 interpreter.

use core::ptr;

use thyra_drivers::mcxn::{ctimer, npu, syscon};
use thyra_kernel::prelude::*;

static PROGRAM: &[u8] = include_bytes!("../model/program.bin");
/// The weights stay in flash: the block is a bus master and reads them
/// there, which is how a product would keep a model. The length is the
/// compiler's `NeutronWeights` size; a new model changes it here.
static WEIGHTS: Aligned<7372> = Aligned(*include_bytes!("../model/weights.bin"));
static GOLDEN_IN: &[u8] = include_bytes!("../model/golden-in.bin");
static GOLDEN_OUT: &[u8] = include_bytes!("../model/golden-out.bin");

pub const WINDOW: usize = 960;
pub const CLASSES: usize = 4;
/// The compiler's standard dump reports the scratch a program needs
/// (`scratchSize`): 2880 bytes for the 960-sample model.
const SCRATCH: usize = 3072;
const _: () = assert!(GOLDEN_IN.len() == 64 * WINDOW && GOLDEN_OUT.len() == 64 * CLASSES, "the golden files do not match the window");

/// Buffers the block reaches over the bus, 16-byte aligned.
#[repr(C, align(16))]
struct Aligned<const N: usize>([u8; N]);

static mut INPUT_BUF: Aligned<WINDOW> = Aligned([0; WINDOW]);
static mut SCRATCH_BUF: Aligned<SCRATCH> = Aligned([0; SCRATCH]);
static mut OUTPUT_BUF: Aligned<16> = Aligned([0; 16]);

/// The 64 held-out windows and the interpreter's scores for them.
pub fn golden() -> (&'static [u8], &'static [u8]) {
    (GOLDEN_IN, GOLDEN_OUT)
}

/// Bring the block up and name its regions; call once.
pub fn prepare() -> npu::Regions {
    syscon::hold_in_reset(syscon::NEUTRON);
    syscon::enable(syscon::NEUTRON);
    npu::irq_install();
    // SAFETY: the buffers are this module's; the block reads them only
    // while `run_program` runs, on this core.
    unsafe {
        let mut r = npu::Regions::new(
            ptr::addr_of!(INPUT_BUF) as u32,
            WEIGHTS.0.as_ptr() as u32,
            ptr::addr_of!(OUTPUT_BUF) as u32,
        );
        r.scratch = ptr::addr_of!(SCRATCH_BUF) as u32;
        r
    }
}

/// Classify one window: the four class scores as the model's int8
/// output, and the microseconds the block took. `None` if the block
/// flagged an error or a job timed out.
pub fn infer(regions: &npu::Regions, window: &[u8; WINDOW]) -> Option<([i8; CLASSES], u32)> {
    // SAFETY: as in `prepare`.
    unsafe {
        (*ptr::addr_of_mut!(INPUT_BUF)).0.copy_from_slice(window);
        (*ptr::addr_of_mut!(OUTPUT_BUF)).0 = [0; 16];
    }
    let t0 = ctimer::micros();
    let run = npu::run_program(PROGRAM, regions, 2_000_000);
    let us = ctimer::micros().wrapping_sub(t0);
    if run.status & npu::STATUS_ERROR != 0 || run.timed_out.is_some() {
        return None;
    }
    let out = unsafe { &(*ptr::addr_of!(OUTPUT_BUF)).0 };
    Some(([out[0] as i8, out[1] as i8, out[2] as i8, out[3] as i8], us))
}

fn argmax(s: &[i8; CLASSES]) -> usize {
    let mut best = 0;
    for i in 1..CLASSES {
        if s[i] > s[best] {
            best = i;
        }
    }
    best
}

/// Phase 2's proof: the 64 held-out windows, against the interpreter.
/// `fourth` relocates the program's one unexplained base pointer into
/// the constants at that offset instead of leaving it as written.
pub fn check(fourth: Option<u32>) {
    let mut regions = prepare();
    if let Some(off) = fourth {
        regions.fourth = regions.consts.wrapping_add(off);
    }
    let n = GOLDEN_IN.len() / WINDOW;
    let (mut exact, mut within_one, mut wrong, mut same_class, mut failed) = (0, 0, 0, 0, 0);
    let (mut us_min, mut us_max, mut us_sum) = (u32::MAX, 0u32, 0u32);
    let mut first_bad: Option<(usize, [i8; 4], [i8; 4])> = None;
    // The error's shape: how many scores are off by 0, 1, 2, 3, more,
    // its worst, and its signed sum per output (a bias shows there).
    let mut by_size = [0u32; 5];
    let mut worst_any = 0i32;
    let mut signed = [0i32; CLASSES];
    for i in 0..n {
        let mut w = [0u8; WINDOW];
        w.copy_from_slice(&GOLDEN_IN[i * WINDOW..(i + 1) * WINDOW]);
        let Some((got, us)) = infer(&regions, &w) else {
            failed += 1;
            continue;
        };
        us_min = us_min.min(us);
        us_max = us_max.max(us);
        us_sum += us;
        let g = &GOLDEN_OUT[i * CLASSES..(i + 1) * CLASSES];
        let want = [g[0] as i8, g[1] as i8, g[2] as i8, g[3] as i8];
        for k in 0..CLASSES {
            let d = got[k] as i32 - want[k] as i32;
            by_size[(d.abs() as usize).min(4)] += 1;
            worst_any = worst_any.max(d.abs());
            signed[k] += d;
        }
        let worst = (0..CLASSES).map(|k| (got[k] as i32 - want[k] as i32).abs()).max().unwrap_or(0);
        match worst {
            0 => exact += 1,
            1 => within_one += 1,
            _ => {
                wrong += 1;
                if first_bad.is_none() {
                    first_bad = Some((i, got, want));
                }
            }
        }
        if argmax(&got) == argmax(&want) {
            same_class += 1;
        }
    }
    let ran = n - failed;
    kprintln!("  {n} windows: {exact} exact, {within_one} within one, {wrong} wrong, {failed} failed to run");
    if ran > 0 {
        kprintln!("  same class as the interpreter: {same_class} of {ran}; block time {us_min} to {us_max} us, mean {} us", us_sum / ran as u32);
    }
    kprintln!(
        "  scores off by 0: {}, 1: {}, 2: {}, 3: {}, more: {}; worst {worst_any}; signed sum per output {:?}",
        by_size[0], by_size[1], by_size[2], by_size[3], by_size[4], signed
    );
    if let Some((i, got, want)) = first_bad {
        kprintln!("  first wrong: window {i}, block {:?}, interpreter {:?}", got, want);
    }
    if failed > 0 {
        kprintln!("  after the last failure: status {:#010x}", npu::read_reg(0));
    }
}
