//! riscv32 architecture support: RV32IMAC in machine mode.
//!
//! The parts this crate targets are soft cores on FPGAs (first: a
//! LiteX VexRiscv on the iCESugar Pro). They own the whole machine:
//! there is no SBI, no supervisor mode and no FPU, so the context
//! switch and trap frame carry integer registers only.
//!
//! Boot contract: the core resets into `_start` (boot.s) with nothing
//! initialised. The board supplies `_thyra_early`, which brings the RAM
//! up from a small boot stack; boot.s then copies the image into RAM if
//! it was stored elsewhere (in flash, say), zeroes .bss and enters the
//! platform's `kmain(0, 0)`. See boot.s for the linker symbols.
//!
//! Interrupts: the CLINT a board hands to `init_clint` is the timer
//! (`mtimecmp`) and the software interrupt (`msip`), as on the K210's
//! M-mode path in `arch/riscv64`. External interrupts come through the
//! LiteX VexRiscv controller, a mask CSR and a pending CSR over 32
//! level lines; `irq_register` takes `EXTERNAL_BASE + <line>`.
//!
//! There are no stack guards on this architecture: no MPU (PMP is not
//! wired up), so a stack overflow corrupts silently rather than
//! faulting.

#![no_std]

#[cfg(target_arch = "riscv32")]
mod imp;
#[cfg(target_arch = "riscv32")]
pub use imp::*;

// Stubs so host-side `cargo check` / rust-analyzer stay green; only the
// riscv32 cross build produces runnable code.
#[cfg(not(target_arch = "riscv32"))]
mod stub {
    pub fn init_irqs_and_timer(_timebase_hz: u64) {
        unimplemented!("riscv32 only")
    }
    pub fn wait_for_interrupt() {}
    pub fn irq_save() -> usize {
        0
    }
    pub fn irq_restore(_flags: usize) {}
    pub fn irq_unmask() {}
    pub unsafe fn init_stack(
        _top: *mut u8,
        _entry: extern "C" fn(usize),
        _arg: usize,
    ) -> *mut u8 {
        unimplemented!("riscv32 only")
    }
    pub unsafe fn context_switch(_save: *mut *mut u8, _load: *mut u8) {
        unimplemented!("riscv32 only")
    }
    pub const IRQ_SOFT: usize = 3;
    pub const EXTERNAL_BASE: usize = 0x1000;
    pub const MAX_SOURCES: usize = 32;
    pub fn irq_register(_line: usize, _handler: fn()) {}
    pub fn irq_handler(_line: usize) -> Option<fn()> {
        None
    }
    pub fn soft_irq_self() {}
    pub fn init_clint(_base: usize) {}
    pub fn timebase_now() -> u64 {
        0
    }
}
#[cfg(not(target_arch = "riscv32"))]
pub use stub::*;

/// Stack-guard hooks. This architecture has none yet (PMP could
/// provide them), so a stack overflow on riscv32 corrupts silently.
pub fn protect_stack(_slot: usize, _base: *mut u8, _len: usize) -> usize {
    0
}
pub fn unprotect_stack(_slot: usize) {}
pub fn unprotect_range(_addr: usize, _len: usize) {}

/// The scheduler hooks bundled for `BootInfo::sched_api`.
pub const SCHED_API: thyra_kernel::sched::ArchApi = thyra_kernel::sched::ArchApi {
    irq_save,
    irq_restore,
    irq_unmask,
    init_stack,
    context_switch,
    protect_stack,
    unprotect_stack,
    unprotect_range,
    core_id: || 0,
    deferred_switch: false,
};

/// Low-power halt, forever.
pub fn park() -> ! {
    loop {
        #[cfg(target_arch = "riscv32")]
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }
}

/// Machine mode has no firmware to ask for a reset: resetting is the
/// board's job, so a board passes its own reset in `BootInfo` and this
/// fallback parks.
pub fn reboot() -> ! {
    thyra_kernel::kprintln!("reboot: no firmware beneath machine mode; halting instead");
    park()
}

/// Measure the CPU clock: `mcycle` counts core cycles while the CLINT's
/// mtime ticks at a known rate, so their ratio is the real frequency.
/// Returns 0 if the timebase is unknown or absent.
pub fn measure_cpu_hz(#[allow(unused_variables)] timebase_hz: u32) -> u32 {
    #[cfg(target_arch = "riscv32")]
    {
        if timebase_hz == 0 {
            return 0;
        }
        // All 64 bits, high-low-high: the measuring code subtracts in
        // u64, so a low word alone would come out near 2^64 across a
        // wrap (every 86 s at 50 MHz).
        let cycles_now = || -> u64 {
            loop {
                let (hi, lo, hi2): (u32, u32, u32);
                unsafe {
                    core::arch::asm!(
                        "csrr {0}, mcycleh", "csrr {1}, mcycle", "csrr {2}, mcycleh",
                        out(reg) hi, out(reg) lo, out(reg) hi2,
                        options(nomem, nostack)
                    )
                };
                if hi == hi2 {
                    return ((hi as u64) << 32) | lo as u64;
                }
            }
        };
        if timebase_now() == 0 && timebase_now() == 0 {
            return 0;
        }
        return thyra_kernel::timer::measure_cycle_hz(timebase_hz, timebase_now, cycles_now);
    }
    #[allow(unreachable_code)]
    0
}

/// Make freshly written bytes executable: fence.i synchronizes the
/// whole hart's instruction stream.
pub fn sync_code(_start: usize, _len: usize) {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence.i")
    };
}
