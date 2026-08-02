//! The real aarch64 implementation (compiled only for the aarch64 target).

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};

use thyra_drivers::gicv2::{GicV2, SPURIOUS};
use thyra_kernel::{kprintln, timer};

global_asm!(include_str!("boot.s"));
global_asm!(include_str!("vectors.s"));
global_asm!(include_str!("switch.s"));

extern "C" {
    fn _thyra_switch(save: *mut *mut u8, load: *mut u8);
    fn _thyra_thread_tramp();
}

/// EL1 physical timer PPI.
const TIMER_INTID: u32 = 30;

// GIC register bases, set once by `init_irqs_and_timer`. Kept as raw
// atomics so the IRQ handler can rebuild the driver handle without locks.
static GICD: AtomicUsize = AtomicUsize::new(0);
static GICC: AtomicUsize = AtomicUsize::new(0);

fn gic() -> GicV2 {
    unsafe { GicV2::new(GICD.load(Ordering::Relaxed), GICC.load(Ordering::Relaxed)) }
}

/// Install the vector table, bring up the GIC, arm the EL1 physical timer
/// at [`timer::TICK_HZ`], and unmask IRQs on this core.
pub fn init_irqs_and_timer(gicd: usize, gicc: usize) {
    extern "C" {
        static _vector_table: u8;
    }
    unsafe {
        let vbar = core::ptr::addr_of!(_vector_table) as u64;
        asm!("msr vbar_el1, {}", "isb", in(reg) vbar);
    }

    GICD.store(gicd, Ordering::Relaxed);
    GICC.store(gicc, Ordering::Relaxed);
    let gic = gic();
    gic.init();
    gic.enable(TIMER_INTID);

    timer_rearm();
    unsafe {
        // CNTP_CTL_EL0.ENABLE = 1, IMASK = 0.
        asm!("msr cntp_ctl_el0, {}", in(reg) 1u64);
        // Clear the I bit in DAIF: IRQs on.
        asm!("msr daifclr, #2");
    }
}

/// Sleep until the next interrupt.
pub fn wait_for_interrupt() {
    unsafe {
        asm!("wfi", options(nomem, nostack));
    }
}

/// Mask IRQs, returning the previous DAIF.
pub fn irq_save() -> usize {
    let daif: u64;
    unsafe {
        asm!("mrs {}, daif", "msr daifset, #2", out(reg) daif);
    }
    daif as usize
}

pub fn irq_restore(flags: usize) {
    unsafe {
        asm!("msr daif, {}", in(reg) flags as u64);
    }
}

/// Build the initial `_thyra_switch` frame for a fresh thread (see
/// switch.s for the layout): x19 = entry, x20 = arg, x30 = trampoline.
///
/// # Safety
/// `top` must be the 16-aligned top of an exclusively-owned stack.
pub unsafe fn init_stack(top: *mut u8, entry: extern "C" fn(usize), arg: usize) -> *mut u8 {
    let frame = top.sub(160) as *mut u64;
    for i in 0..20 {
        frame.add(i).write(0);
    }
    frame.add(0).write(entry as usize as u64); // x19
    frame.add(1).write(arg as u64); // x20
    frame.add(11).write(_thyra_thread_tramp as *const () as usize as u64); // x30
    frame as *mut u8
}

/// # Safety
/// Standard context-switch contract: call with IRQs masked, valid frames.
pub unsafe fn context_switch(save: *mut *mut u8, load: *mut u8) {
    _thyra_switch(save, load);
}

fn timer_rearm() {
    let freq: u64;
    unsafe {
        asm!("mrs {}, cntfrq_el0", out(reg) freq);
        asm!("msr cntp_tval_el0, {}", in(reg) freq / timer::TICK_HZ);
    }
}

#[no_mangle]
extern "C" fn aarch64_irq_handler() {
    let gic = gic();
    let iar = gic.ack();
    let intid = iar & 0x3ff;
    if intid == TIMER_INTID {
        timer_rearm();
        timer::tick();
    } else if intid < SPURIOUS {
        // No owner: report and mask, otherwise the source keeps
        // re-asserting and the CPU never leaves the handler.
        kprintln!("\nspurious IRQ, intid {intid} with no handler — masking it");
        gic.disable(intid);
    }
    if intid < SPURIOUS {
        gic.eoi(iar);
    }
    // After EOI so a preempted thread parks with its interrupt retired;
    // if this switches away, we resume right here when switched back.
    thyra_kernel::sched::maybe_preempt();
}

/// Human-readable name for each of the 16 EL1 vector-table entries.
const VECTOR_NAMES: [&str; 16] = [
    "cur-EL/SP0 sync", "cur-EL/SP0 irq", "cur-EL/SP0 fiq", "cur-EL/SP0 serror",
    "cur-EL/SPx sync", "cur-EL/SPx irq", "cur-EL/SPx fiq", "cur-EL/SPx serror",
    "lower-EL/a64 sync", "lower-EL/a64 irq", "lower-EL/a64 fiq", "lower-EL/a64 serror",
    "lower-EL/a32 sync", "lower-EL/a32 irq", "lower-EL/a32 fiq", "lower-EL/a32 serror",
];

#[no_mangle]
extern "C" fn aarch64_unhandled_exception(vector: u64, esr: u64, elr: u64, far: u64) -> ! {
    kprintln!(
        "\nFATAL EXCEPTION: vector {vector} ({}), esr {esr:#010x} (ec {:#04x}), elr {elr:#x}, far {far:#x}",
        VECTOR_NAMES[(vector as usize).min(15)],
        esr >> 26
    );
    crate::park()
}
