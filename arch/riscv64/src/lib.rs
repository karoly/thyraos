//! riscv64 architecture support.
//!
//! Boot contract: OpenSBI enters `_start` in S-mode with the hart id in
//! `a0` and a device tree pointer in `a1` (only one hart is released at
//! boot; the rest wait in SBI HSM). We set up a stack, zero .bss, and call
//! the platform's `kmain(hartid, dtb)`.
//!
//! Interrupts: the SBI timer drives the tick, `sip.SSIP` provides a
//! software interrupt (`IRQ_SOFT`), and external interrupts arrive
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
/// "SRST", FID 0, type 1 = cold reboot). Both our RISC-V targets boot
/// through OpenSBI, which implements it; if a firmware does not, the
/// ecall returns an error and we park rather than pretend.
pub fn reboot() -> ! {
    #[cfg(target_arch = "riscv64")]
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

/// Measure the CPU clock: `cycle` counts core cycles while `time` ticks
/// at the platform timebase, so their ratio is the real frequency. Both
/// CSRs are readable from S-mode when M-mode firmware enables them
/// (OpenSBI does); returns 0 if the timebase is unknown.
pub fn measure_cpu_hz(#[allow(unused_variables)] timebase_hz: u32) -> u32 {
    #[cfg(target_arch = "riscv64")]
    {
        if timebase_hz == 0 {
            return 0;
        }
        let rd = |csr: &str| -> u64 {
            let v: u64;
            unsafe {
                match csr {
                    "time" => core::arch::asm!("rdtime {}", out(reg) v, options(nomem, nostack)),
                    _ => core::arch::asm!("rdcycle {}", out(reg) v, options(nomem, nostack)),
                }
            }
            v
        };
        let window = (timebase_hz / 50) as u64; // 20 ms
        let t0 = rd("time");
        let c0 = rd("cycle");
        while rd("time").wrapping_sub(t0) < window {}
        let dt = rd("time").wrapping_sub(t0);
        let cycles = rd("cycle").wrapping_sub(c0);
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
