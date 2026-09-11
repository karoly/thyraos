//! ARMv6-M (Cortex-M0, M0+) architecture support.
//!
//! Boot contract, identical to its v7-M sibling: hardware loads SP from
//! vector slot 0 and enters `reset` (slot 1), which zeroes .bss, copies
//! .data from flash and calls the platform's `kmain()`. The platform
//! linker script provides the memory symbols and assembles the vector
//! table (see imp.rs).
//!
//! What this architecture does NOT have, all of which shows up here:
//!
//! - **No load-exclusive/store-exclusive**, so no atomic
//!   read-modify-write. The kernel routes every one through
//!   `thyra_kernel::rmw`, which masks interrupts here.
//! - **No MPU on the parts this targets**, so stack guards are no-ops
//!   and an overflow corrupts silently, as on ARMv7-A and riscv64.
//! - **One fault, and no status registers.** MemManage, BusFault and
//!   UsageFault do not exist; everything escalates to HardFault, and
//!   there is no CFSR, MMFAR or BFAR to say why. The report names the
//!   thread and the instruction that faulted, which is what the stacked
//!   frame can tell us.
//! - **No cycle counter** (no DWT), so cycle-level measurement needs a
//!   board timer rather than the core.
//! - **No caches**, so the code-sync path is barriers only.

#![no_std]

#[cfg(target_arch = "arm")]
mod imp;
#[cfg(target_arch = "arm")]
pub use imp::*;

// Stubs so host-side `cargo check` and rust-analyzer stay green; only
// the thumbv6m cross build produces runnable code.
#[cfg(not(target_arch = "arm"))]
mod stub {
    pub fn init_irqs_and_timer(_cpu_hz: u32) {
        unimplemented!("armv6m only")
    }
    pub fn wait_for_interrupt() {}
    pub fn irq_save() -> usize {
        0
    }
    pub fn irq_restore(_flags: usize) {}
    pub fn irq_unmask() {}
    pub unsafe fn init_stack(_top: *mut u8, _entry: extern "C" fn(usize), _arg: usize) -> *mut u8 {
        unimplemented!("armv6m only")
    }
    pub unsafe fn context_switch(_save: *mut *mut u8, _load: *mut u8) {
        unimplemented!("armv6m only")
    }
    pub fn init_cpu(_vector_table: usize) {}
    pub fn irq_register(_irq: usize, _handler: fn()) {}
    pub fn irq_enable(_irq: usize) {}
    pub fn protect_stack(_slot: usize, _base: *mut u8, _len: usize) -> usize {
        0
    }
    pub fn unprotect_stack(_slot: usize) {}
    pub fn unprotect_range(_addr: usize, _len: usize) {}
    pub fn dcache_clean(_addr: usize, _len: usize) {}
    pub fn dcache_invalidate(_addr: usize, _len: usize) {}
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
    core_id: || 0,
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

/// Reset the SoC via `AIRCR.SYSRESETREQ`, which ARMv6-M defines exactly
/// as v7-M does.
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

/// Re-enter the image at `vector_base` as if freshly reset. Kept for
/// parity with the v7-M crate; no ARMv6-M part in this tree has a peer
/// core to restart, so this is the single-core path only: quiesce the
/// interrupt sources, then reload MSP and jump.
#[allow(unused_variables)]
pub fn restart(vector_base: usize) -> ! {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("cpsid i");
        const SYST_CSR: *mut u32 = 0xE000_E010 as *mut u32;
        const SCB_ICSR: *mut u32 = 0xE000_ED04 as *mut u32;
        // ARMv6-M has exactly one of each NVIC register: 32 lines is the
        // architectural maximum, so there is no array to walk.
        const NVIC_ICER: *mut u32 = 0xE000_E180 as *mut u32;
        const NVIC_ICPR: *mut u32 = 0xE000_E280 as *mut u32;
        core::ptr::write_volatile(SYST_CSR, 0);
        core::ptr::write_volatile(NVIC_ICER, 0xFFFF_FFFF);
        core::ptr::write_volatile(NVIC_ICPR, 0xFFFF_FFFF);
        // A stale PendSV would run the context-switch handler the
        // instant the fresh kernel enables interrupts, before a
        // scheduler exists.
        core::ptr::write_volatile(SCB_ICSR, (1 << 27) | (1 << 25)); // PENDSVCLR | PENDSTCLR
        core::arch::asm!("dsb", "isb");
        let sp = core::ptr::read_volatile(vector_base as *const u32);
        let entry = core::ptr::read_volatile((vector_base + 4) as *const u32);
        core::arch::asm!(
            "msr control, {zero}",
            "isb",
            "msr msp, {sp}",
            "cpsie i",
            "bx {entry}",
            zero = in(reg) 0u32,
            sp = in(reg) sp,
            entry = in(reg) entry,
            options(noreturn),
        );
    }
    #[cfg(not(target_arch = "arm"))]
    unreachable!()
}

/// ARMv6-M has no cycle counter at all: DWT is a v7-M block, and the
/// M0+ does not carry it. A board that wants cycle-level numbers must
/// offer a timer this crate cannot know about, so report "unknown"
/// rather than a figure we cannot stand behind.
pub fn measure_cpu_hz() -> u32 {
    0
}

/// Make freshly written bytes executable. The Cortex-M0+ has no caches
/// of any kind, so the ordering barriers are the whole job: nothing can
/// be holding a stale copy.
pub fn sync_code(_start: usize, _len: usize) {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("dsb", "isb");
    }
}
