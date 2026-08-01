//! aarch64 (ARMv8-A) architecture support.
//!
//! Boot contract: the previous stage (QEMU or U-Boot `booti`/`go`) enters
//! `_start` with the MMU off and a device tree pointer in `x0`. We park
//! secondary cores, set up a stack, zero .bss, and call the platform's
//! `kmain(dtb)`. `__stack_top`, `__bss_start`, `__bss_end` come from the
//! platform linker script.

#![no_std]

#[cfg(target_arch = "aarch64")]
mod imp;
#[cfg(target_arch = "aarch64")]
pub use imp::*;

// Stubs so host-side `cargo check` / rust-analyzer stay green; only the
// aarch64 cross build produces runnable code.
#[cfg(not(target_arch = "aarch64"))]
mod stub {
    pub fn init_irqs_and_timer(_gicd: usize, _gicc: usize) {
        unimplemented!("aarch64 only")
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
        unimplemented!("aarch64 only")
    }
    pub unsafe fn context_switch(_save: *mut *mut u8, _load: *mut u8) {
        unimplemented!("aarch64 only")
    }
}
#[cfg(not(target_arch = "aarch64"))]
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
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("wfe", options(nomem, nostack));
        }
    }
}
