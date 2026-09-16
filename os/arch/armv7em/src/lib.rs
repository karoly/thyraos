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
/// Log every write into a memory-mapped window by trapping and
/// emulating the stores: how a register map is recovered from a closed
/// driver by observation.
#[cfg(target_arch = "arm")]
pub mod mmio_trace;
#[cfg(not(target_arch = "arm"))]
pub mod mmio_trace {
    #[derive(Clone, Copy)]
    pub struct Entry {
        pub offset: u32,
        pub size: u8,
        pub value: u32,
        pub pc: u32,
    }
    pub struct Log {
        pub count: usize,
        pub dropped: u32,
        pub gave_up_at: Option<u32>,
    }
    impl Log {
        pub fn entries(&self) -> &[Entry] {
            &[]
        }
    }
    static EMPTY: Log = Log { count: 0, dropped: 0, gave_up_at: None };
    pub fn arm(_base: u32, _len: u32, _buffer: &'static mut [Entry]) -> bool {
        false
    }
    pub fn disarm() {}
    pub fn log() -> &'static Log {
        &EMPTY
    }
}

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
    pub fn irq_unmask() {}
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
    pub fn protect_stack(_slot: usize, _base: *mut u8, _len: usize) -> usize {
        0
    }
    pub fn unprotect_stack(_slot: usize) {}
    pub fn unprotect_range(_addr: usize, _len: usize) {}
    pub fn dcache_clean(_addr: usize, _len: usize) {}
    pub fn dcache_invalidate(_addr: usize, _len: usize) {}
    pub fn probe_read32(_addr: usize) -> Result<u32, crate::ProbeFault> {
        Err(crate::ProbeFault { cfsr: 0 })
    }
    pub fn probe_write32(_addr: usize, _val: u32) -> Result<(), crate::ProbeFault> {
        Err(crate::ProbeFault { cfsr: 0 })
    }
}
#[cfg(not(target_arch = "arm"))]
pub use stub::*;

/// What a probed access (`probe_read32`, `probe_write32`) ran into, as
/// the Configurable Fault Status Register reported it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeFault {
    pub cfsr: u32,
}

impl ProbeFault {
    /// The fault in words: which of the bus fault flags was set.
    pub fn describe(&self) -> &'static str {
        let bfsr = (self.cfsr >> 8) & 0xff;
        if bfsr & (1 << 1) != 0 {
            "precise bus fault"
        } else if bfsr & (1 << 2) != 0 {
            "imprecise bus fault"
        } else if bfsr & 1 != 0 {
            "instruction bus fault"
        } else if self.cfsr & 0xff != 0 {
            "memory management fault"
        } else if (self.cfsr >> 16) != 0 {
            "usage fault"
        } else {
            "fault with no status flag"
        }
    }
}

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
        // "As if freshly reset" is a promise about peripheral state too.
        // Both halves were learned on silicon:
        // - The previous life's MPU stack guards fault the fresh
        //   startup's .bss/.data writes (DACCVIOL exactly on a guard).
        // - A doorbell IRQ latched while parked fires before the fresh
        //   kernel registers its handler; the spurious-IRQ path then
        //   masks the line and every later cross-core wakeup is lost.
        core::arch::asm!("cpsid i");
        const MPU_CTRL: *mut u32 = 0xE000_ED94 as *mut u32;
        const SYST_CSR: *mut u32 = 0xE000_E010 as *mut u32;
        const SCB_ICSR: *mut u32 = 0xE000_ED04 as *mut u32;
        const NVIC_ICER: usize = 0xE000_E180;
        const NVIC_ICPR: usize = 0xE000_E280;
        core::ptr::write_volatile(MPU_CTRL, 0);
        core::ptr::write_volatile(SYST_CSR, 0);
        for i in 0..8 {
            core::ptr::write_volatile((NVIC_ICER + 4 * i) as *mut u32, 0xFFFF_FFFF);
            core::ptr::write_volatile((NVIC_ICPR + 4 * i) as *mut u32, 0xFFFF_FFFF);
        }
        // Pending SYSTEM exceptions are not in the NVIC: a stale PendSV
        // would run the context-switch handler the instant the fresh
        // kernel enables interrupts, before a scheduler exists.
        core::ptr::write_volatile(SCB_ICSR, (1 << 27) | (1 << 25)); // PENDSVCLR | PENDSTCLR
        core::arch::asm!("dsb", "isb");
        let sp = core::ptr::read_volatile(vector_base as *const u32);
        let entry = core::ptr::read_volatile((vector_base + 4) as *const u32);
        // A real reset enters on MSP, privileged, no FP context. This
        // restart is called from a THREAD, which runs on PSP: without
        // CONTROL=0 the fresh boot would keep running on the dead
        // thread's stack, inside the very .bss it is zeroing.
        // A real reset also clears PRIMASK; the cold-boot path never
        // executes a `cpsie` because it never needed one. Safe here:
        // every interrupt source above is disabled and unpended.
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
