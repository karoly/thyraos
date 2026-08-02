//! The real aarch64 implementation (compiled only for the aarch64 target).

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};

use thyra_drivers::gicv2::{GicV2, SPURIOUS};
use thyra_drivers::gicv3::GicV3;
use thyra_kernel::{kprintln, timer};

global_asm!(include_str!("boot.s"));
global_asm!(include_str!("vectors.s"));
global_asm!(include_str!("switch.s"));

extern "C" {
    fn _thyra_switch(save: *mut *mut u8, load: *mut u8);
    fn _thyra_thread_tramp();
}

// Arch-timer PPIs, per `arm,armv8-timer` (device-tree PPI numbers +16):
// 29 secure physical, 30 non-secure physical, 27 virtual, 26 EL2 physical.
const TIMER_INTID: u32 = 30; // non-secure EL1 physical
const TIMER_INTID_HYP: u32 = 26; // EL2 physical — `GIC_PPI 10`

/// The PPI this core's `CNTP_*` accesses raise: at EL2 under VHE they are
/// the EL2 physical timer, below EL2 the non-secure EL1 one.
fn timer_intid() -> u32 {
    let el: u64;
    unsafe {
        asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack));
    }
    if (el >> 2) & 0x3 == 2 {
        TIMER_INTID_HYP
    } else {
        TIMER_INTID
    }
}

// GIC register bases, set once by `init_irqs_and_timer`. Kept as raw
// atomics so the IRQ handler can rebuild the driver handle without locks.
static GICD: AtomicUsize = AtomicUsize::new(0);
static GICC: AtomicUsize = AtomicUsize::new(0);

fn gic() -> GicV2 {
    unsafe { GicV2::new(GICD.load(Ordering::Relaxed), GICC.load(Ordering::Relaxed)) }
}

// ---- MMU ------------------------------------------------------------------
// Flat identity map: one level-1 table of 512 × 1 GiB blocks covers a
// 39-bit VA space in a single 4 KiB page.
//
// DRAM must be mapped Normal, not Device: LDXR/STXR are only supported on
// Normal memory and every kernel atomic RMW compiles to them. On Device
// memory they abort with DFSC 0x35.

const GIB: usize = 1 << 30;

#[repr(C, align(4096))]
struct PageTable([u64; 512]);

static mut L1: PageTable = PageTable([0; 512]);

// MAIR indices.
const ATTR_DEVICE: u64 = 0; // nGnRnE
const ATTR_NORMAL: u64 = 1; // Write-Back, Read/Write-Allocate

/// Identity-map the address space — `[dram_base, dram_base + dram_len)`
/// as Normal Inner-Shareable Write-Back, the rest as Device — then enable
/// the MMU, D-cache and I-cache.
///
/// # Safety
/// Call once, early in `kmain`, before any atomic read-modify-write.
pub fn init_mmu(dram_base: usize, dram_len: usize) {
    unsafe {
        let table = &mut *core::ptr::addr_of_mut!(L1);
        for (i, e) in table.0.iter_mut().enumerate() {
            let pa = i * GIB;
            // Only fully-covered blocks become Normal; a partially
            // covered one stays Device.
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

// ---- GICv3 ----------------------------------------------------------------
// Distributor and redistributor are MMIO (`drivers::gicv3`); the CPU
// interface is `ICC_*_EL1` system registers, hence this half.

/// GIC generation in use, so the IRQ handler acknowledges through the
/// matching interface. 0 before `init_irqs_and_timer*` runs.
static GIC_GEN: AtomicUsize = AtomicUsize::new(0);
static GICR: AtomicUsize = AtomicUsize::new(0);

fn gicv3() -> GicV3 {
    unsafe { GicV3::new(GICD.load(Ordering::Relaxed), GICR.load(Ordering::Relaxed)) }
}

/// Enable the system-register CPU interface and open the priority mask.
fn gicv3_cpu_interface_on() {
    unsafe {
        // SRE first: until it is set the other ICC_* registers are
        // trapped or RAZ/WI.
        let mut sre: u64;
        asm!("mrs {}, icc_sre_el1", out(reg) sre);
        asm!("msr icc_sre_el1, {}", "isb", in(reg) sre | 1);

        asm!("msr icc_pmr_el1, {}", in(reg) 0xFFu64); // no priority masked
        asm!("msr icc_bpr1_el1, {}", in(reg) 0u64); // no preemption grouping
        asm!("msr icc_igrpen1_el1, {}", "isb", in(reg) 1u64); // Group 1
        // Group 0 too: on parts where secure firmware keeps an interrupt
        // in Group 0 it is only ever offered here, and arrives as FIQ.
        asm!("msr icc_igrpen0_el1, {}", "isb", in(reg) 1u64);
    }
}

/// FIQ handler: Group 0 interrupts, acknowledged through `ICC_IAR0_EL1`
/// / `ICC_EOIR0_EL1` rather than the Group 1 pair.
#[no_mangle]
extern "C" fn aarch64_fiq_handler() {
    let iar = icc_iar0();
    let intid = iar & 0x3ff;
    if intid == timer_intid() {
        timer_rearm();
        timer::tick();
    } else if intid < SPURIOUS {
        kprintln!("\nspurious FIQ, intid {intid} with no handler — masking it");
        gicv3().disable(intid);
    }
    if intid < SPURIOUS {
        icc_eoir0(iar);
    }
    thyra_kernel::sched::maybe_preempt();
}

fn icc_iar0() -> u32 {
    let v: u64;
    unsafe {
        asm!("mrs {}, icc_iar0_el1", out(reg) v, options(nomem, nostack));
    }
    v as u32
}

fn icc_eoir0(iar: u32) {
    unsafe {
        asm!("msr icc_eoir0_el1, {}", in(reg) iar as u64, options(nomem, nostack));
    }
}

fn icc_iar1() -> u32 {
    let v: u64;
    unsafe {
        asm!("mrs {}, icc_iar1_el1", out(reg) v, options(nomem, nostack));
    }
    v as u32
}

fn icc_eoir1(iar: u32) {
    unsafe {
        asm!("msr icc_eoir1_el1, {}", in(reg) iar as u64, options(nomem, nostack));
    }
}

/// Bring up a GICv3 and arm the physical timer. `gicr` is *this core's*
/// redistributor frame.
pub fn init_irqs_and_timer_gicv3(gicd: usize, gicr: usize) {
    init_cpu();

    GICD.store(gicd, Ordering::Relaxed);
    GICR.store(gicr, Ordering::Relaxed);
    GIC_GEN.store(3, Ordering::Relaxed);

    let gic = gicv3();
    gic.init();
    gic.private_to_group1();
    gicv3_cpu_interface_on();
    gic.enable(timer_intid());

    timer_rearm();
    unsafe {
        // Under VHE at EL2 these are the EL2 physical timer.
        asm!("msr cntp_ctl_el0, {}", in(reg) 1u64);
        asm!("msr daifclr, #3"); // I and F: Group 0 arrives as FIQ
    }
}

/// Install the vector table, bring up a GICv2, arm the EL1 physical timer
/// at [`timer::TICK_HZ`], and unmask IRQs on this core.
pub fn init_irqs_and_timer(gicd: usize, gicc: usize) {
    init_cpu();
    GIC_GEN.store(2, Ordering::Relaxed);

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
    }
    let ticks = freq / timer::TICK_HZ;
    unsafe {
        asm!("msr cntp_tval_el0, {}", in(reg) ticks);
    }
}

#[no_mangle]
extern "C" fn aarch64_irq_handler() {
    let v3 = GIC_GEN.load(Ordering::Relaxed) == 3;
    // v3 acknowledges through ICC_IAR1_EL1 rather than an MMIO register.
    let iar = if v3 { icc_iar1() } else { gic().ack() };
    let intid = iar & 0x3ff;
    if intid == timer_intid() {
        timer_rearm();
        timer::tick();
    } else if intid < SPURIOUS {
        // No owner: report and mask, otherwise the source keeps
        // re-asserting and the CPU never leaves the handler.
        kprintln!("\nspurious IRQ, intid {intid} with no handler — masking it");
        if v3 {
            gicv3().disable(intid);
        } else {
            gic().disable(intid);
        }
    }
    if intid < SPURIOUS {
        if v3 {
            icc_eoir1(iar);
        } else {
            gic().eoi(iar);
        }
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
