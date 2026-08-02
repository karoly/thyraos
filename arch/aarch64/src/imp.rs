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
// ---- MMU ------------------------------------------------------------------
// The kernel's atomics compile to LDXR/STXR, and those are only supported
// on Normal memory. With the MMU off ARMv8 treats everything as
// Device-nGnRnE, so the first `taken.swap` in `Task::spawn` aborts with
// DFSC 0x35, "unsupported exclusive access" — which is exactly how the
// RTD1619B failed. Rather than inherit whatever mapping a bootloader
// happens to leave (U-Boot hands the T3 over at EL2, and dropping to EL1
// leaves EL1 with no translation regime at all), own the tables.
//
// One level-1 table of 512×1 GiB blocks covers a 39-bit VA space in a
// single 4 KiB page: DRAM as Normal Inner-Shareable Write-Back so
// exclusives work, everything else as Device for MMIO.

const GIB: usize = 1 << 30;

#[repr(C, align(4096))]
struct PageTable([u64; 512]);

static mut L1: PageTable = PageTable([0; 512]);

// MAIR indices.
const ATTR_DEVICE: u64 = 0; // nGnRnE
const ATTR_NORMAL: u64 = 1; // Write-Back, Read/Write-Allocate

/// Identity-map the address space, with `[dram_base, dram_base+dram_len)`
/// as Normal cacheable and everything else as Device, then enable the MMU
/// and caches.
///
/// # Safety
/// Call once, early in `kmain`, before anything performs an atomic
/// read-modify-write. The mapping is identity, so the currently executing
/// code and stack stay addressable across the switch.
pub fn init_mmu(dram_base: usize, dram_len: usize) {
    unsafe {
        let table = &mut *core::ptr::addr_of_mut!(L1);
        for (i, e) in table.0.iter_mut().enumerate() {
            let pa = i * GIB;
            // Normal only where the block lies wholly inside DRAM; a
            // partially covered block stays Device, which is the safe way
            // to be wrong.
            let normal = pa >= dram_base && pa + GIB <= dram_base + dram_len;
            let (attr, sh) = if normal {
                (ATTR_NORMAL, 3u64) // inner shareable
            } else {
                (ATTR_DEVICE, 0u64)
            };
            *e = (pa as u64)
                | (1 << 10)      // AF: accessed
                | (sh << 8)      // SH
                | (0 << 6)       // AP: RW at EL1
                | (attr << 2)    // AttrIndx
                | 0b01;          // level-1 block descriptor
        }

        // attr0 = Device-nGnRnE, attr1 = Normal WB RW-allocate.
        let mair: u64 = 0x00 | (0xFF << 8);
        asm!("msr mair_el1, {}", in(reg) mair);

        // Physical address size the implementation supports.
        let mmfr0: u64;
        asm!("mrs {}, id_aa64mmfr0_el1", out(reg) mmfr0);
        let ips = (mmfr0 & 0xF).min(5);

        // 39-bit VA (T0SZ=25), 4 KiB granule, walks inner-shareable and
        // cached; TTBR1 disabled since we map only the low half.
        let tcr: u64 = 25
            | (1 << 8)      // IRGN0: WB WA
            | (1 << 10)     // ORGN0: WB WA
            | (3 << 12)     // SH0: inner shareable
            | (0 << 14)     // TG0: 4 KiB
            | (1 << 23)     // EPD1: no TTBR1 walks
            | (ips << 32);  // IPS
        asm!("msr tcr_el1, {}", in(reg) tcr);
        asm!("msr ttbr0_el1, {}", in(reg) table as *const _ as u64);
        asm!("isb");

        asm!("tlbi vmalle1", "dsb ish", "isb");

        let mut sctlr: u64;
        asm!("mrs {}, sctlr_el1", out(reg) sctlr);
        sctlr |= (1 << 0) | (1 << 2) | (1 << 12); // M | C | I
        asm!("msr sctlr_el1, {}", in(reg) sctlr);
        asm!("isb");
    }
}

/// Install the exception vectors. Separate from the interrupt controller
/// on purpose: a board being brought up before its GIC driver exists
/// still needs faults to report themselves, otherwise the first bug is a
/// silent hang with no evidence. Call this first in `kmain`.
pub fn init_cpu() {
    extern "C" {
        static _vector_table: u8;
    }
    unsafe {
        let vbar = core::ptr::addr_of!(_vector_table) as u64;
        asm!("msr vbar_el1, {}", "isb", in(reg) vbar);
    }
}

pub fn init_irqs_and_timer(gicd: usize, gicc: usize) {
    init_cpu();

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
