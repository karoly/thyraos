//! riscv64 architecture support.
//!
//! Boot contract: OpenSBI enters `_start` in S-mode with the hart id in
//! `a0` and a device tree pointer in `a1` (only one hart is released at
//! boot; the rest wait in SBI HSM). We set up a stack, zero .bss, and call
//! the platform's `kmain(hartid, dtb)`.

#![no_std]

#[cfg(target_arch = "riscv64")]
mod imp;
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
}
#[cfg(not(target_arch = "riscv64"))]
pub use stub::*;

/// Stack-guard hook: no hardware watchpoint/MMU wiring yet on this arch.
pub fn protect_stack(_slot: usize, _base: *mut u8) {}

/// The scheduler hooks bundled for `BootInfo::sched_api`.
pub const SCHED_API: thyra_kernel::sched::ArchApi = thyra_kernel::sched::ArchApi {
    irq_save,
    irq_restore,
    init_stack,
    context_switch,
    protect_stack,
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
