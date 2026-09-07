//! ARMv7-A (Cortex-A7 and friends) architecture support, 32-bit.
//!
//! Boot contract: a bootloader (U-Boot `go`) enters `_start` in SVC mode
//! with the DTB pointer in r2. We park secondary cores, name the boot
//! core, set up per-mode stacks, zero .bss and call the platform's
//! `kmain(dtb)`, which is expected to call `mmu::take_over` before it
//! starts the scheduler.
//!
//! Interrupts come through the same GICv2 driver the aarch64 port uses;
//! the timer is the ARM generic timer reached through CP15.

#![no_std]

#[cfg(target_arch = "arm")]
mod imp;
#[cfg(target_arch = "arm")]
pub use imp::*;

#[cfg(target_arch = "arm")]
pub mod mmu;

// Stubs so host-side `cargo check` stays green.
#[cfg(not(target_arch = "arm"))]
mod stub {
    pub fn init_cpu() {}
    pub fn init_irqs_and_timer(_gicd: usize, _gicc: usize) {
        unimplemented!("armv7a only")
    }
    pub fn wait_for_interrupt() {}
    pub fn measure_cpu_hz() -> u32 {
        0
    }
    pub fn mpidr() -> usize {
        0
    }
    pub fn core_id() -> usize {
        0
    }
    pub unsafe fn set_core_index(_i: usize) {}
    pub fn secondary_entry() -> usize {
        0
    }
    pub fn online_mask() -> usize {
        1
    }
    pub fn core_mpidr(_i: usize) -> Option<usize> {
        None
    }
    pub fn prepare_secondary(_core: usize) {}
    pub fn sgi_to(_target: usize, _intid: u32) {}
    pub fn init_ipi() {}
    pub fn irq_stats(_i: usize) -> (usize, Option<usize>) {
        (0, None)
    }
    pub fn irq_save() -> usize {
        0
    }
    pub fn irq_restore(_flags: usize) {}
    pub fn irq_unmask() {}
    pub fn protect_stack(_slot: usize, _base: *mut u8, _len: usize) -> usize {
        0
    }
    pub fn unprotect_stack(_slot: usize) {}
    pub fn unprotect_range(_addr: usize, _len: usize) {}
    pub unsafe fn init_stack(
        _top: *mut u8,
        _entry: extern "C" fn(usize),
        _arg: usize,
    ) -> *mut u8 {
        unimplemented!("armv7a only")
    }
    pub unsafe fn context_switch(_save: *mut *mut u8, _load: *mut u8) {
        unimplemented!("armv7a only")
    }
}
#[cfg(not(target_arch = "arm"))]
pub use stub::*;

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
    core_id,
    deferred_switch: false,
};

/// Low-power halt, forever.
pub fn park() -> ! {
    loop {
        #[cfg(target_arch = "arm")]
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }
}

/// Make freshly written bytes executable: clean D-cache lines to the
/// point of unification, invalidate I-cache and branch predictor.
pub fn sync_code(start: usize, len: usize) {
    unsafe {
        let mut a = start & !63;
        while a < start + len {
            core::arch::asm!("mcr p15, 0, {0}, c7, c11, 1", in(reg) a); // DCCMVAU
            a += 64;
        }
        core::arch::asm!("dsb");
        core::arch::asm!("mcr p15, 0, {0}, c7, c5, 0", in(reg) 0usize); // ICIALLU
        core::arch::asm!("mcr p15, 0, {0}, c7, c5, 6", in(reg) 0usize); // BPIALL
        core::arch::asm!("dsb", "isb");
    }
}
