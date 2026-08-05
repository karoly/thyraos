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
    pub fn init_cpu() {}
    pub fn irq_register(_intid: usize, _handler: fn()) {}
    pub fn sgi_self(_intid: u32) {}
    pub fn sgi_to(_target: usize, _intid: u32) {}
    pub fn init_ipi() {}
    pub fn psci_cpu_on(_target_mpidr: u64, _core: u64) -> i64 {
        unimplemented!("aarch64 only")
    }
    pub fn online_mask() -> usize {
        1
    }
    pub fn core_id() -> usize {
        0
    }
    pub fn register_boot_core() {}
    pub fn init_mmu(_dram_base: usize, _dram_len: usize) {}
    pub fn init_irqs_and_timer_gicv3(_gicd: usize, _gicr: usize) {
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
    pub fn protect_stack(_slot: usize, _base: *mut u8, _len: usize) {}
    pub fn unprotect_stack(_slot: usize) {}
    pub fn unprotect_range(_addr: usize, _len: usize) {}
}
#[cfg(not(target_arch = "aarch64"))]
pub use stub::*;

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
    core_id: core_id,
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

/// Reset the machine via PSCI `SYSTEM_RESET`.
///
/// The conduit depends on where we run. From EL1 under a hypervisor the
/// call goes up with `HVC`; from EL2 there is no hypervisor above us —
/// with VHE an `HVC` lands back in our own vectors — so it must be `SMC`
/// to reach EL3 firmware. Getting this wrong halts the board instead of
/// resetting it.
pub fn reboot() -> ! {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        const SYSTEM_RESET: u64 = 0x8400_0009;
        let el: u64;
        core::arch::asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack));
        if (el >> 2) & 0x3 == 2 {
            core::arch::asm!("smc #0", in("x0") SYSTEM_RESET, options(nomem, nostack));
        } else {
            core::arch::asm!("hvc #0", in("x0") SYSTEM_RESET, options(nomem, nostack));
            core::arch::asm!("smc #0", in("x0") SYSTEM_RESET, options(nomem, nostack));
        }
    }
    park()
}

#[cfg(target_arch = "aarch64")]
fn cntpct() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntpct_el0", out(reg) v, options(nomem, nostack));
    }
    v
}

#[cfg(target_arch = "aarch64")]
fn pmccntr() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("mrs {}, pmccntr_el0", out(reg) v, options(nomem, nostack));
    }
    v
}

/// Measure the CPU clock rather than trusting a transcribed constant:
/// count CPU cycles (PMU) across a fixed window of the generic timer,
/// which ticks at `CNTFRQ_EL0` independently of the core clock. Returns
/// 0 where no reference is available.
pub fn measure_cpu_hz() -> u32 {
    #[cfg(target_arch = "aarch64")]
    {
        let freq: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq);
        }
        if freq == 0 {
            return 0;
        }
        unsafe {
            let mut pmcr: u64;
            core::arch::asm!("mrs {}, pmcr_el0", out(reg) pmcr);
            pmcr = (pmcr | 1 | (1 << 2)) & !(1 << 3); // enable, reset, no /64
            core::arch::asm!("msr pmcr_el0, {}", in(reg) pmcr);
            core::arch::asm!("msr pmcntenset_el0, {}", in(reg) 1u64 << 31);
            core::arch::asm!("isb");
        }
        let window = freq / 50; // 20 ms
        let t0 = cntpct();
        let c0 = pmccntr();
        while cntpct().wrapping_sub(t0) < window {}
        let dt = cntpct().wrapping_sub(t0);
        let cycles = pmccntr().wrapping_sub(c0);
        if dt == 0 {
            return 0;
        }
        return ((cycles * freq) / dt) as u32;
    }
    #[allow(unreachable_code)]
    0
}

/// Make freshly written bytes executable: dc cvau + ic ivau over the
/// range, with the barriers the ARM ARM prescribes for self-modifying
/// code.
pub fn sync_code(start: usize, len: usize) {
    unsafe {
        let mut a = start & !63;
        while a < start + len {
            core::arch::asm!("dc cvau, {0}", in(reg) a);
            a += 64;
        }
        core::arch::asm!("dsb ish");
        let mut a = start & !63;
        while a < start + len {
            core::arch::asm!("ic ivau, {0}", in(reg) a);
            a += 64;
        }
        core::arch::asm!("dsb ish", "isb");
    }
}
