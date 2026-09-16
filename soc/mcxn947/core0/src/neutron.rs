//! Running one convolution on the eIQ Neutron N1-16 through NXP's own
//! runtime, to prove the accelerator works under ThyraOS and to measure
//! what the closed runtime costs the OS. This is deliberately walled off
//! behind the `npu-nxp` feature and its own directory of vendored
//! binaries, so nothing here touches the base OS build.
//!
//! The runtime is `libNeutronDriver.a` and `libNeutronFirmware.a` from
//! NXP's eIQ Neutron SDK (target `mcxn94x`, version-matched to the
//! compiler). They are almost self-contained: the only symbols they
//! need from us are `memcpy`, `memset` (the image already provides
//! these) and three logging calls stubbed below. They are built
//! hard-float (VFP argument passing) while this image is soft-float; the
//! linker tolerates the mix because the API passes only pointers and
//! ints, and the block's own float math just needs the FPU enabled,
//! which `enable_fpu` does.
//!
//! The call sequence mirrors NXP's TensorFlow-Lite-Micro kernel:
//! `neutronInit`, then `neutronModelPrepare` with the compiler's
//! microcode and weights, then `neutronRunBlocking` with input and
//! output buffers. The microcode, weights and a golden output come from
//! converting a 16-channel 8x8 convolution (see tools/neutron); the
//! golden is that same model run on the host CPU, so a match proves the
//! NPU computed the layer correctly.

use core::ffi::{c_char, c_void};
use core::ptr;

use thyra_drivers::mcxn::syscon;
use thyra_kernel::kprintln;

// ---- the vendored model and test vectors -----------------------------------

static MICROCODE: &[u8] = include_bytes!("../npu-nxp/microcode.bin");
static WEIGHTS: &[u8] = include_bytes!("../npu-nxp/weights.bin");
static KERNELS: &[u8] = include_bytes!("../npu-nxp/kernels.bin");
static INPUT: &[u8] = include_bytes!("../npu-nxp/input.bin");
static GOLDEN: &[u8] = include_bytes!("../npu-nxp/golden.bin");
/// The compiler's sequencer program for the same convolution: the
/// `(logical register, value)` stream, replayed natively by `npunative`.
static PROGRAM: &[u8] = include_bytes!("../npu-nxp/program.bin");
/// The physical write log the MMIO trace recorded from NXP's runtime
/// for the same convolution, replayed verbatim by `npunxp replay`.
static TRACE: &[u8] = include_bytes!("../npu-nxp/trace.bin");
/// The buffer bases the traced image used, read off the log itself.
const TRACED_WEIGHTS: u32 = 0x2000_b610;
const TRACED_INPUT: u32 = 0x2000_c810;
const TRACED_OUTPUT: u32 = 0x2000_8200;

/// The native run: the same convolution, driven by ThyraOS's own driver
/// through the physical register map, with no NXP code on the board.
/// The weights and the program are the compiler's; the input is the
/// same fixed vector; the output is checked against the same golden.
pub fn run_native() {
    run_ours(false);
}

/// Replay the traced physical write log verbatim (see `run_trace`).
pub fn run_replay() {
    run_ours(true);
}

fn run_ours(replay: bool) {
    use thyra_drivers::mcxn::npu;
    // A fresh block: reset it the way a driver would, then release.
    syscon::hold_in_reset(syscon::NEUTRON);
    syscon::enable(syscon::NEUTRON);
    let (w, inp, out) = unsafe {
        (
            copy_into(&mut *ptr::addr_of_mut!(WEIGHTS_BUF), WEIGHTS) as u32,
            copy_into(&mut *ptr::addr_of_mut!(INPUT_BUF), INPUT) as u32,
            ptr::addr_of_mut!(OUTPUT_BUF) as u32,
        )
    };
    unsafe { (*ptr::addr_of_mut!(OUTPUT_BUF)).0 = [0; 1024] };
    let regions = npu::Regions { input: inp, consts: w, result: out };
    let t0 = thyra_drivers::mcxn::ctimer::micros();
    let run = if replay {
        let old = npu::Regions { input: TRACED_INPUT, consts: TRACED_WEIGHTS, result: TRACED_OUTPUT };
        npu::run_trace(TRACE, &old, &regions, 2_000_000)
    } else {
        npu::run_program(PROGRAM, &regions, 2_000_000)
    };
    let us = thyra_drivers::mcxn::ctimer::micros().wrapping_sub(t0);
    kprintln!(
        "  {} jobs in {us} us (294,912 MACs; the M33 reference takes 54,500 us), status {:#010x}, longest busy wait {} polls{}{}",
        run.jobs,
        run.status,
        run.busy_polls_max,
        if run.timed_out.is_some() { " (job timed out)" } else { "" },
        if run.unmapped > 0 { " (unmapped registers skipped)" } else { "" }
    );
    if run.status & npu::STATUS_ERROR != 0 {
        return kprintln!("  the block flagged an error");
    }
    if let Some(j) = run.timed_out {
        kprintln!("  job {j} never reported done; after the kick:");
        for (name, r) in [("+000", 0u16), ("+040", 16), ("+0d0", 52), ("+0d4", 53), ("+0d8", 54), ("+3fc", 255)] {
            kprintln!("    {name} = {:#010x}", npu::read_reg(r));
        }
        let got = unsafe { &(*ptr::addr_of!(OUTPUT_BUF)).0 };
        let written = got.iter().filter(|&&b| b != 0).count();
        kprintln!("    output buffer: {written} of {} bytes non-zero; first {} {} {} {} {} {} {} {}", got.len(), got[0] as i8, got[1] as i8, got[2] as i8, got[3] as i8, got[4] as i8, got[5] as i8, got[6] as i8, got[7] as i8);
        return;
    }
    let got = unsafe { &(*ptr::addr_of!(OUTPUT_BUF)).0 };
    let mut mismatches = 0;
    let mut worst = 0i32;
    for (&g, &o) in GOLDEN.iter().zip(got.iter()) {
        if g != o {
            mismatches += 1;
            worst = worst.max(((g as i8) as i32 - (o as i8) as i32).abs());
        }
    }
    if mismatches == 0 {
        kprintln!("  MATCH: all {} bytes equal the host golden, with no NXP code on the board", GOLDEN.len());
    } else {
        kprintln!("  {mismatches} of {} bytes differ from golden, worst by {worst}", GOLDEN.len());
        let (g, o) = (GOLDEN, got);
        kprintln!("  golden[0..8] {} {} {} {} {} {} {} {}", g[0] as i8, g[1] as i8, g[2] as i8, g[3] as i8, g[4] as i8, g[5] as i8, g[6] as i8, g[7] as i8);
        kprintln!("  npu   [0..8] {} {} {} {} {} {} {} {}", o[0] as i8, o[1] as i8, o[2] as i8, o[3] as i8, o[4] as i8, o[5] as i8, o[6] as i8, o[7] as i8);
    }
}

// ---- the driver ABI (from NeutronDriver.h) ---------------------------------

#[repr(C)]
struct ModelConfig {
    microcode: *const c_void,
    weights: *const c_void,
    kernels: *const c_void,
    timeout_seconds: u32,
    subgraph_name: *const c_char,
}

#[repr(C)]
struct DataConfig {
    inputs: *const *const c_void,
    outputs: *const *mut c_void,
    scratch: *mut c_void,
    scratch_weights: *mut c_void,
}

extern "C" {
    fn neutronInit() -> i32;
    fn neutronDeinit() -> i32;
    fn neutronGetModelContextSize() -> usize;
    fn neutronModelPrepare(mcfg: *const ModelConfig, hdl: *mut *mut c_void) -> i32;
    fn neutronRunBlocking(hdl: *mut c_void, dcfg: *const DataConfig) -> i32;
}

// ---- the three libc symbols the runtime needs, stubbed ---------------------
//
// Only its error and version-string paths call these, so a safe no-op is
// enough for a run that succeeds; they exist so the link resolves.

// Declared with only their fixed arguments, not as C variadics (which
// would need a nightly feature). The runtime passes more arguments; on
// the AAPCS the caller cleans them up, so reading only the fixed ones
// is safe. Only error and version-string paths reach these.
#[no_mangle]
extern "C" fn snprintf(buf: *mut c_char, size: usize, _fmt: *const c_char) -> i32 {
    if size > 0 && !buf.is_null() {
        unsafe { *buf = 0 };
    }
    0
}

#[no_mangle]
extern "C" fn printf(_fmt: *const c_char) -> i32 {
    0
}

#[no_mangle]
extern "C" fn puts(_s: *const c_char) -> i32 {
    0
}

// ---- 16-byte-aligned buffers the block reaches over the bus ----------------

#[repr(C, align(16))]
struct Aligned<const N: usize>([u8; N]);

static mut MICROCODE_BUF: Aligned<512> = Aligned([0; 512]);
static mut WEIGHTS_BUF: Aligned<4096> = Aligned([0; 4096]);
static mut KERNELS_BUF: Aligned<16> = Aligned([0; 16]);
static mut INPUT_BUF: Aligned<1024> = Aligned([0; 1024]);
static mut OUTPUT_BUF: Aligned<1024> = Aligned([0; 1024]);
static mut SCRATCH_BUF: Aligned<8192> = Aligned([0; 8192]);
/// The driver's model context, sized by `neutronGetModelContextSize`.
static mut CONTEXT_BUF: Aligned<4096> = Aligned([0; 4096]);

/// Open the FPU (CP10 and CP11 full access): the hard-float runtime's
/// VFP instructions fault without it, and the ROM hands the core over
/// with it closed.
fn enable_fpu() {
    const CPACR: usize = 0xE000_ED88;
    unsafe {
        let v = ptr::read_volatile(CPACR as *const u32);
        ptr::write_volatile(CPACR as *mut u32, v | (0b11 << 20) | (0b11 << 22));
        core::arch::asm!("dsb", "isb");
    }
}

fn copy_into<const N: usize>(dst: &mut Aligned<N>, src: &[u8]) -> *mut c_void {
    dst.0[..src.len()].copy_from_slice(src);
    dst.0.as_mut_ptr() as *mut c_void
}

/// Prepare the model and run one convolution, comparing the block's
/// output against the host golden. Returns nothing; it prints the whole
/// story, since this is a bring-up probe rather than a service.
pub fn run() {
    run_inner(false);
}

/// The oracle run: the same convolution with the accelerator's 4 KiB
/// window read-only in the MPU, so every register write the runtime
/// makes is trapped, logged and emulated. The log, printed afterwards,
/// is the physical register map: which offset receives which value, in
/// which order, with the trigger writes marking the job boundaries.
pub fn run_traced() {
    // The whole peripheral space, not just the NPU: whatever the runtime
    // touches elsewhere (bus security, clocks, priorities) is what a
    // native driver is missing, and only a wide trace shows it. Reads
    // still pass; the console is quiet while it is armed.
    use thyra_arch_armv7em::mmio_trace::Entry;
    const BASE: u32 = 0x4000_0000;
    const NPU: u32 = 0x400B_E000;
    /// The trace log, lent to the facility: this feature pays for it,
    /// not every image.
    static mut TRACE_LOG: [Entry; 768] = [Entry { offset: 0, size: 0, value: 0, pc: 0 }; 768];
    // SAFETY: the shell thread is the only user, and the facility holds
    // the buffer only between arm and disarm below.
    let buffer = unsafe { &mut *ptr::addr_of_mut!(TRACE_LOG) };
    if !thyra_arch_armv7em::mmio_trace::arm(BASE, 0x1000_0000, buffer) {
        return kprintln!("  this core cannot trap the window");
    }
    run_inner(true);
    thyra_arch_armv7em::mmio_trace::disarm();
    let log = thyra_arch_armv7em::mmio_trace::log();
    kprintln!("  {} writes logged{}", log.count, if log.dropped > 0 { ", and more dropped" } else { "" });
    if let Some(pc) = log.gave_up_at {
        kprintln!("  INCOMPLETE: a store at pc {pc:#010x} could not be decoded; the window was opened there");
    }
    let mut npu = 0;
    for (i, e) in log.entries().iter().enumerate() {
        let addr = BASE + e.offset;
        if e.size == 0 {
            kprintln!("  [{i:4}] {addr:#010x} ?? opcode {:#010x} at pc {:#010x}", e.value, e.pc);
            continue;
        }
        if (NPU..NPU + 0x1000).contains(&addr) {
            npu += 1;
            continue;
        }
        kprintln!("  [{i:4}] {addr:#010x} <- {:#010x}{} at pc {:#010x}", e.value, if e.size == 4 { "" } else if e.size == 2 { " (h)" } else { " (b)" }, e.pc);
    }
    kprintln!("  {npu} of those were NPU-window writes (not listed); the rest are what the runtime does elsewhere");
}

fn run_inner(traced: bool) {
    enable_fpu();
    syscon::enable(syscon::NEUTRON);

    let err = unsafe { neutronInit() };
    kprintln!("  neutronInit -> {err:#010x}");
    if err != 0 {
        return;
    }

    let ctx_size = unsafe { neutronGetModelContextSize() };
    kprintln!("  model context size {ctx_size} bytes (have 4096)");
    if ctx_size > 4096 {
        return kprintln!("  context does not fit the static buffer");
    }

    // SAFETY: the shell thread is the only user of these statics, and
    // the run is synchronous, so there is no aliasing.
    let (mc, w, k, ctx) = unsafe {
        (
            copy_into(&mut *ptr::addr_of_mut!(MICROCODE_BUF), MICROCODE),
            copy_into(&mut *ptr::addr_of_mut!(WEIGHTS_BUF), WEIGHTS),
            copy_into(&mut *ptr::addr_of_mut!(KERNELS_BUF), KERNELS),
            ptr::addr_of_mut!(CONTEXT_BUF) as *mut c_void,
        )
    };

    let mcfg = ModelConfig {
        microcode: mc,
        weights: w,
        kernels: k,
        timeout_seconds: 5,
        subgraph_name: ptr::null(),
    };
    let mut handle: *mut c_void = ctx;
    let err = unsafe { neutronModelPrepare(&mcfg, &mut handle) };
    kprintln!("  neutronModelPrepare -> {err:#010x}");
    if err != 0 {
        return;
    }

    let (inp, out, scratch) = unsafe {
        (
            copy_into(&mut *ptr::addr_of_mut!(INPUT_BUF), INPUT),
            ptr::addr_of_mut!(OUTPUT_BUF) as *mut c_void,
            ptr::addr_of_mut!(SCRATCH_BUF) as *mut c_void,
        )
    };
    let inputs: [*const c_void; 1] = [inp];
    let outputs: [*mut c_void; 1] = [out];
    let dcfg = DataConfig {
        inputs: inputs.as_ptr(),
        outputs: outputs.as_ptr(),
        scratch,
        scratch_weights: ptr::null_mut(),
    };
    let err = unsafe { neutronRunBlocking(handle, &dcfg) };
    kprintln!("  neutronRunBlocking -> {err:#010x}");
    if err != 0 {
        unsafe { neutronDeinit() };
        return;
    }

    // Compare the block's output to the host golden.
    let got = unsafe { &(*ptr::addr_of!(OUTPUT_BUF)).0 };
    let mut mismatches = 0;
    let mut first = None;
    for (i, (&g, &o)) in GOLDEN.iter().zip(got.iter()).enumerate() {
        if g != o {
            mismatches += 1;
            if first.is_none() {
                first = Some((i, g, o));
            }
        }
    }
    if mismatches == 0 {
        kprintln!("  MATCH: all {} output bytes equal the host golden", GOLDEN.len());
    } else {
        kprintln!("  {mismatches} of {} bytes differ from golden", GOLDEN.len());
        if let Some((i, g, o)) = first {
            kprintln!("  first at byte {i}: golden {g} (0x{:02x}), npu {o} (0x{:02x})", g as u8, o as u8);
        }
        let g = GOLDEN;
        let o = got;
        kprintln!(
            "  golden[0..8] {} {} {} {} {} {} {} {}",
            g[0] as i8, g[1] as i8, g[2] as i8, g[3] as i8, g[4] as i8, g[5] as i8, g[6] as i8, g[7] as i8);
        kprintln!(
            "  npu   [0..8] {} {} {} {} {} {} {} {}",
            o[0] as i8, o[1] as i8, o[2] as i8, o[3] as i8, o[4] as i8, o[5] as i8, o[6] as i8, o[7] as i8);
    }
    unsafe { neutronDeinit() };
}
