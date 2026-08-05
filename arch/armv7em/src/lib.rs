//! ARMv7E-M (Cortex-M4/M7) architecture support.
//!
//! Boot contract: hardware loads SP from vector slot 0 and enters `reset`
//! (slot 1), which zeroes .bss, copies .data from flash, and calls the
//! platform's `kmain()`. The platform linker script provides the memory
//! symbols and assembles the vector table (see imp.rs).

#![no_std]

#[cfg(target_arch = "arm")]
mod imp;
#[cfg(target_arch = "arm")]
pub use imp::*;

// Stubs so host-side `cargo check` / rust-analyzer stay green; only the
// thumbv7em cross build produces runnable code.
#[cfg(not(target_arch = "arm"))]
mod stub {
    pub fn init_irqs_and_timer(_cpu_hz: u32) {
        unimplemented!("armv7em only")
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
        unimplemented!("armv7em only")
    }
    pub unsafe fn context_switch(_save: *mut *mut u8, _load: *mut u8) {
        unimplemented!("armv7em only")
    }
    pub fn init_cpu(_vector_table: usize) {}
    pub fn irq_register(_irq: usize, _handler: fn()) {}
    pub fn irq_enable(_irq: usize) {}
    pub fn protect_stack(_slot: usize, _base: *mut u8) {}
    pub fn dcache_clean(_addr: usize, _len: usize) {}
    pub fn dcache_invalidate(_addr: usize, _len: usize) {}
}
#[cfg(not(target_arch = "arm"))]
pub use stub::*;

/// The scheduler hooks bundled for `BootInfo::sched_api`.
pub const SCHED_API: thyra_kernel::sched::ArchApi = thyra_kernel::sched::ArchApi {
    irq_save,
    irq_restore,
    init_stack,
    context_switch,
    protect_stack,
    deferred_switch: true,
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

/// Reset the SoC via `AIRCR.SYSRESETREQ`: architectural on Cortex-M, so
/// every armv7e-m board gets this for free. On dual-core parts this
/// resets the whole device, not just the requesting core.
pub fn reboot() -> ! {
    #[cfg(target_arch = "arm")]
    unsafe {
        const AIRCR: *mut u32 = 0xE000_ED0C as *mut u32;
        // VECTKEY (0x05FA) must accompany the write or it is ignored.
        core::ptr::write_volatile(AIRCR, 0x05FA_0004);
        core::arch::asm!("dsb");
    }
    park()
}

/// Re-enter the image at `vector_base` as if freshly reset: reload MSP
/// from word 0 and jump to the reset handler in word 1, interrupts
/// masked. For a secondary core on an AMP part this restarts just this
/// core's kernel, where SYSRESETREQ would take the whole SoC down.
/// The startup code re-runs .data/.bss init; PRIMASK stays set until
/// the fresh kernel enables interrupts behind valid state.
#[allow(unused_variables)]
pub fn restart(vector_base: usize) -> ! {
    #[cfg(target_arch = "arm")]
    unsafe {
        let sp = core::ptr::read_volatile(vector_base as *const u32);
        let entry = core::ptr::read_volatile((vector_base + 4) as *const u32);
        core::arch::asm!(
            "cpsid i",
            "msr msp, {sp}",
            "bx {entry}",
            sp = in(reg) sp,
            entry = in(reg) entry,
            options(noreturn),
        );
    }
    #[cfg(not(target_arch = "arm"))]
    unreachable!()
}

/// Cortex-M has a cycle counter (DWT) but no clock source independent of
/// the core; SysTick is derived from it, so timing cycles against ticks
/// is circular. Measuring here needs a board-level reference (the LSE
/// crystal on the H745), so report "unknown" rather than a number we
/// cannot stand behind.
pub fn measure_cpu_hz() -> u32 {
    0
}

/// Make freshly written bytes executable: clean D-cache to the point
/// of unification, invalidate I-cache over the range. On cores without
/// caches (Cortex-M4) the SCB maintenance registers are RAZ/WI and
/// this degrades to barriers.
pub fn sync_code(start: usize, len: usize) {
    const DCCMVAU: usize = 0xE000_EF64;
    const ICIMVAU: usize = 0xE000_EF58;
    unsafe {
        let mut a = start & !31;
        while a < start + len {
            core::ptr::write_volatile(DCCMVAU as *mut u32, a as u32);
            a += 32;
        }
        core::arch::asm!("dsb");
        let mut a = start & !31;
        while a < start + len {
            core::ptr::write_volatile(ICIMVAU as *mut u32, a as u32);
            a += 32;
        }
        core::arch::asm!("dsb", "isb");
    }
}
