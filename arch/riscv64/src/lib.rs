//! riscv64 architecture support.
//!
//! Boot contract: OpenSBI enters `_start` in S-mode with the hart id in
//! `a0` and a device tree pointer in `a1` (only one hart is released at
//! boot; the rest wait in SBI HSM). We set up a stack, zero .bss, and call
//! the platform's `kmain(hartid, dtb)`.
//!
//! With the `m-mode` feature there is no SBI: the boot ROM enters
//! `_start` in machine mode with every hart running (`boot.s` parks all
//! but hart 0), and the CLINT a board hands to `init_clint` replaces
//! SBI as the timer and the software-interrupt source.
//!
//! Interrupts: the SBI timer (or CLINT `mtimecmp`) drives the tick, the
//! software interrupt is `IRQ_SOFT`, and external interrupts arrive
//! through the [`plic`] module once a board calls `init_plic`.
//! `irq_register` takes `EXTERNAL_BASE + <PLIC source>` for those.
//!
//! There are no stack guards on this architecture: `protect_stack` is
//! a no-op, so a stack overflow corrupts silently rather than
//! faulting.

#![no_std]

#[cfg(target_arch = "riscv64")]
mod imp;
#[cfg(target_arch = "riscv64")]
pub mod plic;
#[cfg(target_arch = "riscv64")]
pub use imp::*;

// Stubs so host-side `cargo check` / rust-analyzer stay green; only the
// riscv64 cross build produces runnable code.
#[cfg(not(target_arch = "riscv64"))]
mod stub {
    pub fn init_irqs_and_timer(_timebase_hz: u64) {
        unimplemented!("riscv64 only")
    }
    pub fn wait_for_interrupt() {}
    pub fn irq_save() -> usize {
        0
    }
    pub fn irq_restore(_flags: usize) {}
    pub unsafe fn init_stack(
        _top: *mut u8,
        _entry: extern "C" fn(usize),
        _arg: usize,
    ) -> *mut u8 {
        unimplemented!("riscv64 only")
    }
    pub unsafe fn context_switch(_save: *mut *mut u8, _load: *mut u8) {
        unimplemented!("riscv64 only")
    }
    pub const IRQ_SOFT: usize = 1;
    pub const EXTERNAL_BASE: usize = 0x1000;
    pub fn irq_register(_line: usize, _handler: fn()) {}
    pub fn irq_handler(_line: usize) -> Option<fn()> {
        None
    }
    pub fn soft_irq_self() {}
    pub fn init_plic(_base: usize, _context: usize) -> bool {
        false
    }
    pub fn init_clint(_base: usize) {}
    pub fn timebase_now() -> u64 {
        0
    }
}
#[cfg(not(target_arch = "riscv64"))]
pub use stub::*;

/// Stack-guard hooks. This architecture has none: there is no MPU, and
/// the MMU is not wired up, so a stack overflow on riscv64 corrupts
/// silently instead of faulting. That is a real gap, not an oversight
/// in this file; see docs/api.md.
pub fn protect_stack(_slot: usize, _base: *mut u8, _len: usize) {}
pub fn unprotect_stack(_slot: usize) {}
pub fn unprotect_range(_addr: usize, _len: usize) {}

/// The scheduler hooks bundled for `BootInfo::sched_api`.
pub const SCHED_API: thyra_kernel::sched::ArchApi = thyra_kernel::sched::ArchApi {
    irq_save,
    irq_restore,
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
        #[cfg(target_arch = "riscv64")]
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }
}

/// Reset the machine through the SBI System Reset extension (EID
/// "SRST", FID 0, type 1 = cold reboot). The S-mode targets boot
/// through OpenSBI, which implements it; if a firmware does not, the
/// ecall returns an error and we park rather than pretend.
///
/// In M-mode there is no SBI to call (the ecall would land in our own
/// trap handler as "ecall from M"): resetting is the board's job, so a
/// board passes its own reset in `BootInfo` and this fallback parks.
pub fn reboot() -> ! {
    #[cfg(all(target_arch = "riscv64", feature = "m-mode"))]
    thyra_kernel::kprintln!("reboot: no SBI beneath machine mode; halting instead");
    #[cfg(all(target_arch = "riscv64", not(feature = "m-mode")))]
    {
        // On success this never returns. SRST is an *optional* extension:
        // QEMU's OpenSBI has it, the SG2000's build does not, so a return
        // means "unsupported" and we say so instead of parking silently.
        let err: isize;
        unsafe {
            core::arch::asm!(
                "ecall",
                inlateout("a0") 1usize => err, // cold reboot -> error code
                in("a1") 0usize,               // reason: none
                in("a6") 0usize,               // FID: system_reset
                in("a7") 0x5352_5354usize,     // EID: SRST
                options(nostack)
            );
        }
        thyra_kernel::kprintln!("reboot: SBI SRST unavailable (error {err}); halting instead");
    }
    park()
}

/// Measure the CPU clock: `cycle` counts core cycles while the
/// platform timebase ticks at a known rate, so their ratio is the real
/// frequency. The timebase is read through [`timebase_now`] rather
/// than `rdtime`, because in M-mode there is no firmware to emulate
/// the `time` CSR and on the K210 the instruction traps; `rdcycle`
/// reads at every privilege level. Returns 0 if the timebase is
/// unknown or absent.
pub fn measure_cpu_hz(#[allow(unused_variables)] timebase_hz: u32) -> u32 {
    #[cfg(target_arch = "riscv64")]
    {
        if timebase_hz == 0 {
            return 0;
        }
        let cycles_now = || -> u64 {
            let v: u64;
            unsafe { core::arch::asm!("rdcycle {}", out(reg) v, options(nomem, nostack)) };
            v
        };
        let t0 = timebase_now();
        // A timebase that reads 0 twice is absent (M-mode with no
        // CLINT adopted), not merely slow; waiting on it would spin
        // forever.
        if t0 == 0 && timebase_now() == 0 {
            return 0;
        }
        let window = (timebase_hz / 50) as u64; // 20 ms
        let c0 = cycles_now();
        while timebase_now().wrapping_sub(t0) < window {}
        let dt = timebase_now().wrapping_sub(t0);
        let cycles = cycles_now().wrapping_sub(c0);
        if dt == 0 {
            return 0;
        }
        return ((cycles * timebase_hz as u64) / dt) as u32;
    }
    #[allow(unreachable_code)]
    0
}

/// Make freshly written bytes executable. RISC-V takes the sledgehammer:
/// fence.i synchronizes the whole hart's instruction stream.
pub fn sync_code(_start: usize, _len: usize) {
    unsafe { core::arch::asm!("fence.i") };
}
