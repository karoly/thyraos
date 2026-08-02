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

/// Arch-timer PPIs, per the `arm,armv8-timer` binding (device-tree PPI
/// numbers are relative to 16): secure physical 29, non-secure physical
/// 30, virtual 27, EL2 physical 26.
const TIMER_INTID: u32 = 30; // non-secure EL1 physical
const TIMER_INTID_VIRT: u32 = 27;
const TIMER_INTID_HYP: u32 = 26; // EL2 physical — `GIC_PPI 10`

/// Which arch-timer PPI this core's `CNTP_*` accesses actually raise.
///
/// Mirrors Linux's `arch_timer_select_ppi()`: running at EL2 makes
/// `is_kernel_in_hyp_mode()` true and selects `ARCH_TIMER_HYP_PPI`,
/// because with VHE the `CNTP_*` registers *are* the EL2 physical timer.
/// Below EL2 the same registers are the non-secure EL1 physical timer.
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

// ---- GICv3 ----------------------------------------------------------------
// v3 keeps the distributor in MMIO (drivers::gicv3) but moves the per-core
// CPU interface into system registers, which only exist on aarch64 — hence
// this half living here rather than in the shared drivers crate.

/// Which controller `init_irqs_and_timer*` brought up, so the IRQ handler
/// acknowledges through the right interface. 0 = none yet.
static GIC_GEN: AtomicUsize = AtomicUsize::new(0);
static GICR: AtomicUsize = AtomicUsize::new(0);

fn gicv3() -> GicV3 {
    unsafe { GicV3::new(GICD.load(Ordering::Relaxed), GICR.load(Ordering::Relaxed)) }
}

/// Enable the system-register CPU interface and open the priority mask.
fn gicv3_cpu_interface_on() {
    unsafe {
        // SRE must be set before any other ICC_* register is touched;
        // without it they are trapped or RAZ/WI.
        let mut sre: u64;
        asm!("mrs {}, icc_sre_el1", out(reg) sre);
        asm!("msr icc_sre_el1, {}", "isb", in(reg) sre | 1);

        asm!("msr icc_pmr_el1, {}", in(reg) 0xFFu64); // no priority masked
        asm!("msr icc_bpr1_el1, {}", in(reg) 0u64); // no preemption grouping
        asm!("msr icc_igrpen1_el1, {}", "isb", in(reg) 1u64); // Group 1 on
        // Also Group 0. Where secure firmware owns the grouping and leaves
        // the timer PPI in Group 0, this is the only interface that will
        // ever offer it — and it arrives as FIQ, not IRQ.
        asm!("msr icc_igrpen0_el1, {}", "isb", in(reg) 1u64);
    }
}

/// Group 0 interrupts arrive as FIQ. Same work as the IRQ handler, but
/// acknowledged through the Group 0 registers.
#[no_mangle]
extern "C" fn aarch64_fiq_handler() {
    let iar = icc_iar0();
    let intid = iar & 0x3ff;
    if intid == timer_intid() || intid == TIMER_INTID_VIRT {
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

/// Bring up a GICv3 and arm the EL1 physical timer. `gicr` is *this
/// core's* redistributor frame.
pub fn init_irqs_and_timer_gicv3(gicd: usize, gicr: usize) {
    init_cpu();

    GICD.store(gicd, Ordering::Relaxed);
    GICR.store(gicr, Ordering::Relaxed);
    GIC_GEN.store(3, Ordering::Relaxed);

    let gic = gicv3();
    gic.init();
    gic.private_to_group1();
    gicv3_cpu_interface_on();
    // Enable both candidates. Firmware owns the physical EL1 timer on some
    // parts (ATF marks it Secure), leaving only the virtual one usable
    // from Non-secure EL1; enabling both costs nothing and the handler
    // accepts either.
    gic.enable(timer_intid());

    timer_rearm();
    unsafe {
        // CNTP_*, which under VHE at EL2 is the EL2 physical timer — the
        // same registers Linux programs for ARCH_TIMER_HYP_PPI.
        asm!("msr cntp_ctl_el0, {}", in(reg) 1u64);
    }

    unsafe {
        // Clear both I and F: Group 0 is delivered as FIQ.
        asm!("msr daifclr, #3");
    }

    gicv3_report(gicd, gicr);
}

/// Unmask a shared peripheral interrupt on whichever GIC is live.
pub fn irq_enable(intid: u32) {
    if GIC_GEN.load(Ordering::Relaxed) == 3 {
        gicv3().enable(intid);
    } else {
        gic().enable(intid);
    }
}

/// Bring-up diagnostic that runs *after* interrupts are unmasked, so it
/// can distinguish the remaining causes of a missing tick instead of
/// guessing:
///
/// * `ISTATUS` never sets            -> the timer itself is not firing
/// * pending on the redistributor?   -> if not, this is the wrong frame
///   (`GICR_TYPER`'s affinity says whose it is) or the PPI is not enabled
/// * pending but `HPPIR1` is 1023    -> not a Group 1 interrupt, so
///   `ICC_IGRPEN1_EL1` will never deliver it
/// * `HPPIR1` == 30                  -> the CPU interface has it and
///   delivery is being blocked (DAIF or priority mask)
fn gicv3_report(gicd: usize, gicr: usize) {
    let (sre, pmr, grpen): (u64, u64, u64);
    let freq: u64;
    unsafe {
        asm!("mrs {}, icc_sre_el1", out(reg) sre);
        asm!("mrs {}, icc_pmr_el1", out(reg) pmr);
        asm!("mrs {}, icc_igrpen1_el1", out(reg) grpen);
        asm!("mrs {}, cntfrq_el0", out(reg) freq);
    }

    // Wait out at least one tick period so the timer has certainly fired.
    let mut ctl: u64 = 0;
    for _ in 0..40 {
        unsafe {
            for _ in 0..100_000 {
                asm!("nop", options(nomem, nostack));
            }
            asm!("mrs {}, cntv_ctl_el0", out(reg) ctl);
        }
        if (ctl >> 2) & 1 == 1 {
            break;
        }
    }

    let (typer, ispend, isenab, hppir): (u64, u32, u32, u64);
    unsafe {
        typer = core::ptr::read_volatile((gicr + 0x0008) as *const u64);
        ispend = core::ptr::read_volatile((gicr + 0x1_0200) as *const u32);
        isenab = core::ptr::read_volatile((gicr + 0x1_0100) as *const u32);
        asm!("mrs {}, icc_hppir1_el1", out(reg) hppir);
    }
    let dctlr = unsafe { core::ptr::read_volatile(gicd as *const u32) };

    kprintln!("[gicv3] SRE {sre:#x} PMR {pmr:#x} IGRPEN1 {grpen:#x} GICD_CTLR {dctlr:#x}");
    kprintln!(
        "[gicv3] GICR_TYPER {typer:#x} (affinity {:#x}, last {}) ISENABLER0 {isenab:#x}",
        typer >> 32,
        (typer >> 4) & 1
    );
    let hppir0: u64;
    unsafe {
        asm!("mrs {}, icc_hppir0_el1", out(reg) hppir0);
    }
    kprintln!(
        "[gicv3] CNTV_CTL {ctl:#x} (ISTATUS {}) ISPENDR0 {ispend:#x} HPPIR1 {hppir} HPPIR0 {hppir0}",
        (ctl >> 2) & 1
    );
    let _ = freq;
    kprintln!(
        "[gicv3] IGROUPR0 {:#x} ticks so far: {}",
        gicv3().igroupr0(),
        timer::ticks()
    );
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
    if intid == timer_intid() || intid == TIMER_INTID_VIRT {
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
