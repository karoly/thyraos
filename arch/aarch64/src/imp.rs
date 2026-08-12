//! The real aarch64 implementation (compiled only for the aarch64 target).

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};

use thyra_drivers::gicv2::{GicV2, SPURIOUS};
use thyra_drivers::gicv3::GicV3;
use thyra_kernel::hook::AtomicHook;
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
const TIMER_INTID_HYP: u32 = 26; // EL2 physical: `GIC_PPI 10`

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

// ---- SMP: PSCI bring-up ----------------------------------------------------

/// Per-core stacks for secondaries (slot 0 belongs to the primary,
/// which uses the linker's stack; the asm entry indexes by core id).
/// Sized to match `SECONDARY_STACK_SIZE` in boot.s.
///
/// The alignment is load-bearing: AArch64 faults on an unaligned SP
/// (SCTLR.SA), and the fault lands on a core whose vectors are not
/// installed yet, so it hangs with no report. A plain `[u8; N]` has
/// alignment 1 and made exactly that happen on the T3.
#[repr(align(16))]
struct SecondaryStacks([[u8; 16384]; 4]);

#[no_mangle]
static mut _THYRA_SECONDARY_STACKS: SecondaryStacks = SecondaryStacks([[0; 16384]; 4]);

/// MPIDR of each core we have started, indexed by core number: a
/// secondary identifies ITSELF against this table once its MMU is on,
/// rather than trusting a value handed to it (firmware may clobber the
/// register, and a stale read would silently make it core 0).
static CORE_MPIDR: [AtomicUsize; 8] = [const { AtomicUsize::new(usize::MAX) }; 8];

/// Which core the primary is currently starting. The secondary entry
/// reads its index from here (see boot.s); bring-up is serialized by
/// the caller, which waits for the online bit before starting another.
#[no_mangle]
static mut _THYRA_PENDING_CORE: usize = 0;

/// MMU/vector configuration the primary established, replayed verbatim
/// by each secondary: deriving it twice invites the two to disagree.
static SAVED_TTBR0: AtomicUsize = AtomicUsize::new(0);
static SAVED_TCR: AtomicUsize = AtomicUsize::new(0);
static SAVED_MAIR: AtomicUsize = AtomicUsize::new(0);
static SAVED_SCTLR: AtomicUsize = AtomicUsize::new(0);
/// Cores that reached Rust on their own stack and finished their own
/// setup: evidence, not intent (bit N = core N).
static ONLINE: AtomicUsize = AtomicUsize::new(1);

/// Which core is executing, as the scheduler's index: matched from
/// MPIDR against the table the primary published (0 for the boot core,
/// whose MPIDR the platform registers at init).
/// This core's scheduler index, from `TPIDR_EL1`: one instruction.
///
/// It used to derive the index from MPIDR and scan the table on every
/// call, and since every critical section calls it, that showed up as
/// 703 ns per empty `with_irqs_off` on the T3. A per-core register is
/// what it is for.
pub fn core_id() -> usize {
    let v: u64;
    unsafe { asm!("mrs {}, tpidr_el1", out(reg) v, options(nomem, nostack)) };
    v as usize
}

/// Stamp this core's index into `TPIDR_EL1`; called once per core as
/// it comes up, before anything takes a critical section.
fn set_core_index(i: usize) {
    unsafe { asm!("msr tpidr_el1, {}", "isb", in(reg) i as u64) };
}

/// Slow path: which index this core's MPIDR corresponds to, used once
/// during bring-up to establish `TPIDR_EL1`.
fn core_id_from_mpidr() -> usize {
    let mpidr: u64;
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack)) };
    let me = mpidr as usize & 0xff_ffff;
    (0..CORE_MPIDR.len())
        .find(|&i| CORE_MPIDR[i].load(Ordering::Relaxed) == me)
        .unwrap_or(0)
}

/// Record the boot core's MPIDR so [`core_id`] can name it 0.
pub fn register_boot_core() {
    let mpidr: u64;
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack)) };
    CORE_MPIDR[0].store(mpidr as usize & 0xff_ffff, Ordering::Release);
    set_core_index(0);
}

/// Which cores have reported themselves online.
pub fn online_mask() -> usize {
    ONLINE.load(Ordering::Acquire)
}

/// How PSCI calls reach the firmware: `smc` where an EL3 secure monitor
/// serves them (real SoCs), `hvc` where the layer above is a hypervisor
/// (QEMU virt boots the kernel at EL1 with no EL3 and serves PSCI at
/// its built-in EL2).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PsciConduit {
    Smc,
    Hvc,
}

/// PSCI CPU_ON (SMC64 0xC400_0003): ask firmware to start `target_mpidr`
/// at our secondary entry, passing `core` as the context id (the entry
/// receives it in x0). Returns the PSCI status: 0 = success,
/// -4 = already on.
pub fn psci_cpu_on(target_mpidr: u64, core: u64, conduit: PsciConduit) -> i64 {
    extern "C" {
        fn _thyra_secondary_start();
    }
    // SAFETY: bring-up is serialized; the started core reads this once
    // before any other core can be started.
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!(_THYRA_PENDING_CORE), core as usize) };
    if (core as usize) < CORE_MPIDR.len() {
        CORE_MPIDR[core as usize].store(target_mpidr as usize, Ordering::Release);
    }
    // The starting core runs with its MMU and caches OFF until it
    // replays ours, so every byte it fetches or reads must be in DRAM,
    // not dirty in THIS core's cache: our image arrived by chainload
    // and our published values (stacks, pending slot, saved MMU config)
    // were written with caches on. Clean the whole image to the point
    // of coherency before releasing it. Same lesson as the i.MX7's
    // "instruction fetch does not snoop L1D", one core further out.
    clean_image_to_poc();
    let entry = _thyra_secondary_start as usize as u64;
    let ret: i64;
    unsafe {
        match conduit {
            PsciConduit::Smc => asm!(
                "smc #0",
                inlateout("x0") 0xC400_0003u64 => ret,
                in("x1") target_mpidr,
                in("x2") entry,
                in("x3") core,
                options(nostack),
            ),
            PsciConduit::Hvc => asm!(
                "hvc #0",
                inlateout("x0") 0xC400_0003u64 => ret,
                in("x1") target_mpidr,
                in("x2") entry,
                in("x3") core,
                options(nostack),
            ),
        }
    }
    ret
}

/// Clean this core's D-cache over the whole loaded image (text through
/// bss) to the point of coherency, so a core running without caches
/// sees exactly what we wrote.
fn clean_image_to_poc() {
    extern "C" {
        static __bss_end: u8;
        fn _start();
    }
    let start = _start as usize & !(PAGE - 1);
    let end = unsafe { core::ptr::addr_of!(__bss_end) } as usize;
    // Page by page, skipping armed stack guards: `dc cvac` is a data
    // access, so an unmapped guard page inside the image faults the
    // sweep (CM data abort). A guard page holds no live data by
    // definition, so there is nothing to clean there.
    let mut page = start;
    while page < end {
        let guarded = GUARD_VA.iter().any(|g| g.load(Ordering::Relaxed) == page);
        if !guarded {
            let stop = end.min(page + PAGE);
            let mut a = page;
            while a < stop {
                unsafe { asm!("dc cvac, {}", in(reg) a) };
                a += 64;
            }
        }
        page += PAGE;
    }
    unsafe { asm!("dsb sy", "isb") };
}

/// Secondary-core Rust entry, called from the PSCI stub on that core's
/// own stack. Replays the primary's MMU (atomics are UNPREDICTABLE with
/// the MMU off, so nothing else may run first), installs vectors, wakes
/// this core's GIC redistributor and CPU interface, then reports itself
/// online and returns to the stub's park loop.
#[no_mangle]
extern "C" fn _thyra_secondary_main(_x0: u64) -> ! {
    // SAFETY: written by the primary before the SMC that started us.
    let core = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(_THYRA_PENDING_CORE)) } as u64;
    unsafe {
        let mair = SAVED_MAIR.load(Ordering::Acquire) as u64;
        let tcr = SAVED_TCR.load(Ordering::Acquire) as u64;
        let ttbr0 = SAVED_TTBR0.load(Ordering::Acquire) as u64;
        let sctlr = SAVED_SCTLR.load(Ordering::Acquire) as u64;
        if ttbr0 != 0 {
            asm!(
                "msr mair_el1, {mair}",
                "msr tcr_el1, {tcr}",
                "msr ttbr0_el1, {ttbr0}",
                "isb",
                "tlbi vmalle1",
                "dsb nsh",
                "isb",
                "msr sctlr_el1, {sctlr}",
                "isb",
                mair = in(reg) mair,
                tcr = in(reg) tcr,
                ttbr0 = in(reg) ttbr0,
                sctlr = in(reg) sctlr,
            );
        }
    }
    // Who am I? Match this core's MPIDR against what the primary asked
    // firmware to start.
    let mpidr: u64;
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr) };
    let me = mpidr as usize & 0xff_ffff;
    let core = (0..CORE_MPIDR.len())
        .find(|&i| CORE_MPIDR[i].load(Ordering::Acquire) == me)
        .unwrap_or(core as usize) as u64;
    // From here on this core answers `core_id()` in one instruction.
    set_core_index(core as usize);
    let _ = core_id_from_mpidr; // kept for bring-up diagnosis
    init_cpu();
    if GIC_GEN.load(Ordering::Relaxed) == 3 {
        gicv3().private_to_group1();
        gicv3_cpu_interface_on();
    } else {
        // GICv2: the CPU interface (PMR/CTLR) is banked per core, so
        // this core must open its own; the distributor write repeats
        // core 0's and is harmless.
        gic().init();
    }
    ONLINE.fetch_or(1 << core, Ordering::AcqRel);

    // Join the scheduler: adopt this core's idle thread, arm this
    // core's own timer (the generic timer is per-core, and only core 0
    // advances the global tick), then idle. From here the timer IRQ
    // preempts this core into whatever affinity allows.
    unsafe { thyra_kernel::sched::secondary_start(core as usize) };
    if GIC_GEN.load(Ordering::Relaxed) == 3 {
        gicv3().enable(timer_intid());
        gicv3().enable(RESCHED_SGI); // this core's reschedule IPI
    } else {
        // ISENABLER0 (intids below 32) is banked per core too.
        gic().enable(timer_intid());
        gic().enable(RESCHED_SGI);
    }
    timer_rearm();
    unsafe {
        asm!("msr cntp_ctl_el0, {}", in(reg) 1u64);
        asm!("msr daifclr, #3");
    }
    loop {
        unsafe { asm!("wfi") };
    }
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
/// Second level for the gigabyte holding this image, so 4 KiB stack
/// guards can later be carved out of its 2 MiB blocks.
static mut L2: PageTable = PageTable([0; 512]);
const TWO_MIB: usize = 2 * 1024 * 1024;
const NORMAL_ATTRS: u64 = (1 << 10) | (3 << 8) | (ATTR_NORMAL << 2);

// MAIR indices.
const ATTR_DEVICE: u64 = 0; // nGnRnE
const ATTR_NORMAL: u64 = 1; // Write-Back, Read/Write-Allocate

/// Identity-map the address space: `[dram_base, dram_base + dram_len)`
/// as Normal Inner-Shareable Write-Back, the rest as Device: then enable
/// the MMU, D-cache and I-cache.
///
/// # Safety
/// Call once, early in `kmain`, before any atomic read-modify-write.
pub fn init_mmu(dram_base: usize, dram_len: usize) {
    // Before anything can fault: the sync-fault vector switches SP to
    // this, and a zero here turns any fault into a silent reboot loop.
    fault_stack_init(0);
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

        // Everything below happens with the MMU still OFF, which is the
        // only safe time to change mapping GRANULARITY: turning a live
        // block into a table needs FEAT_BBM level 2, which the A53/A55
        // lack, and Linux refuses to split live mappings without it
        // (arch/arm64/mm/mmu.c). So the gigabyte holding the image is
        // split into 2 MiB blocks, and the regions that will hold task
        // stacks are page-mapped, once, up front. Arming a guard later
        // then only flips a leaf descriptor.
        extern "C" {
            fn _start();
            static __bss_start: u8;
            static __bss_end: u8;
        }
        let image_gib = (_start as usize) / GIB;
        let l2 = &mut *core::ptr::addr_of_mut!(L2);
        for (j, e) in l2.0.iter_mut().enumerate() {
            let pa = image_gib * GIB + j * TWO_MIB;
            let normal = pa >= dram_base && pa + TWO_MIB <= dram_base + dram_len;
            *e = if normal {
                (pa as u64) | NORMAL_ATTRS | 0b01
            } else {
                (pa as u64) | (1 << 10) | (ATTR_DEVICE << 2) | 0b01
            };
        }
        table.0[image_gib] = (l2.0.as_ptr() as u64) | 0b11;

        let bss_start = core::ptr::addr_of!(__bss_start) as usize & !(TWO_MIB - 1);
        let bss_end = core::ptr::addr_of!(__bss_end) as usize;
        let mut region = bss_start;
        let mut slot = 0;
        while region < bss_end && slot < L3_COUNT {
            page_map_region(region, slot);
            region += TWO_MIB;
            slot += 1;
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

        // Record what this core just established so secondaries can
        // replay it exactly (see `_thyra_secondary_main`).
        SAVED_MAIR.store(mair as usize, Ordering::Release);
        SAVED_TCR.store(tcr as usize, Ordering::Release);
        SAVED_TTBR0.store(table as *const _ as usize, Ordering::Release);
        SAVED_SCTLR.store(sctlr as usize, Ordering::Release);
    }
}

// ---- MMU stack guards ------------------------------------------------------
// The MPU gives Cortex-M a no-access region at each stack's base; the
// MMU gives A-class the same containment with an unmapped page. Both
// need the stack base to be guard-aligned, so a stack whose base is not
// page-aligned is left unguarded rather than guarding its neighbour.

/// 2 MiB regions we can page-map (stacks live in a few of them).
const L3_COUNT: usize = 4;
static mut L3: [PageTable; L3_COUNT] = [const { PageTable([0; 512]) }; L3_COUNT];
static L3_VA: [AtomicUsize; L3_COUNT] = [const { AtomicUsize::new(usize::MAX) }; L3_COUNT];
static GUARD_VA: [AtomicUsize; 32] = [const { AtomicUsize::new(0) }; 32];
const PAGE: usize = 4096;

/// The L3 table covering `va`'s 2 MiB region, splitting that L2 block
/// into pages on first use. `None` once the tables run out.
unsafe fn l3_for(va: usize) -> Option<&'static mut PageTable> {
    let region = va & !(TWO_MIB - 1);
    (0..L3_COUNT)
        .find(|&i| L3_VA[i].load(Ordering::Relaxed) == region)
        .map(|i| &mut (*core::ptr::addr_of_mut!(L3))[i])
}

/// Page-map one 2 MiB region. Called only while the MMU is OFF: turning
/// a live block into a table needs FEAT_BBM level 2, which the A53/A55
/// lack, and Linux refuses to split live mappings without it
/// (arch/arm64/mm/mmu.c). Doing it anyway leaves the old 2 MiB entry in
/// the TLB, so an "unmapped" guard page still resolves and an overflow
/// corrupts its neighbour in silence.
unsafe fn page_map_region(region: usize, slot: usize) {
    let t = &mut (*core::ptr::addr_of_mut!(L3))[slot];
    for (j, e) in t.0.iter_mut().enumerate() {
        *e = ((region + j * PAGE) as u64) | NORMAL_ATTRS | 0b11; // page
    }
    L3_VA[slot].store(region, Ordering::Relaxed);
    let l2 = &mut *core::ptr::addr_of_mut!(L2);
    l2.0[(region / TWO_MIB) % 512] = (t.0.as_ptr() as u64) | 0b11; // table
}

unsafe fn set_page(va: usize, mapped: bool) -> bool {
    let Some(t) = l3_for(va) else { return false };
    t.0[(va % TWO_MIB) / PAGE] = if mapped { (va as u64) | NORMAL_ATTRS | 0b11 } else { 0 };
    asm!(
        "dsb ishst",
        "tlbi vaae1is, {page}",
        "dsb ish",
        "isb",
        page = in(reg) (va >> 12) as u64,
    );
    true
}

/// Arm an unmapped guard page at a task stack's base.
pub fn protect_stack(slot: usize, base: *mut u8, len: usize) -> usize {
    let va = base as usize;
    // A guard must sit BELOW live stack, never over it: a stack of one
    // page or less would be entirely inside its own guard.
    // The guard consumes the stack's lowest page, so only guard stacks
    // with room to spare: at 8 KiB a 4 KiB guard leaves 4 KiB usable
    // and fires on healthy code. Cortex-M's 256-byte MPU guard has no
    // such problem, which is why the threshold lives in the arch.
    if slot == 0 || slot >= GUARD_VA.len() || va % PAGE != 0 || len < 4 * PAGE {
        return 0;
    }
    unsafe {
        if set_page(va, false) {
            GUARD_VA[slot].store(va, Ordering::Relaxed);
            return PAGE;
        }
    }
    0
}

pub fn unprotect_stack(slot: usize) {
    if slot >= GUARD_VA.len() {
        return;
    }
    let va = GUARD_VA[slot].swap(0, Ordering::Relaxed);
    if va != 0 {
        unsafe { set_page(va, true) };
    }
}

pub fn unprotect_range(addr: usize, len: usize) {
    for slot in 0..GUARD_VA.len() {
        let va = GUARD_VA[slot].load(Ordering::Relaxed);
        if va >= addr && va < addr + len {
            unprotect_stack(slot);
        }
    }
}

// ---- interrupt registry ----------------------------------------------------

/// Handlers by INTID (SGIs and PPIs live below 32, SPIs above). The
/// dispatch below owns the timer; everything else comes from here.
const MAX_INTID: usize = 256;
static HANDLERS: [AtomicHook<fn()>; MAX_INTID] = [const { AtomicHook::new() }; MAX_INTID];

pub fn irq_register(intid: usize, handler: fn()) {
    if intid >= MAX_INTID {
        return;
    }
    HANDLERS[intid].set(handler);
    if GIC_GEN.load(Ordering::Relaxed) == 3 {
        gicv3().enable(intid as u32);
    } else {
        gic().enable(intid as u32);
    }
}

fn run_handler(intid: u32) -> bool {
    match HANDLERS.get(intid as usize).and_then(|h| h.get()) {
        Some(f) => {
            f();
            true
        }
        None => false,
    }
}

/// Send a software-generated interrupt to THIS core: the measurable
/// stand-in for a hardware event, so interrupt latency is timed
/// through the real dispatch path. GICv2 pends it through the
/// distributor's SGIR; GICv3 through ICC_SGI1R_EL1, whose target is an
/// affinity plus a bitmask of Aff0 within it.
/// Send a software-generated interrupt to core `target` (its index in
/// the scheduler's numbering, matched through the MPIDR table the
/// primary published). This is the kernel's IPI: without it a core
/// idling in `wfi` only notices new work at its next timer tick.
pub fn sgi_to(target: usize, intid: u32) {
    if GIC_GEN.load(Ordering::Relaxed) == 3 {
        let mpidr = CORE_MPIDR
            .get(target)
            .map(|m| m.load(Ordering::Relaxed))
            .filter(|&m| m != usize::MAX)
            .unwrap_or(0) as u64;
        let val = (1u64 << (mpidr & 0xf))
            | (((mpidr >> 8) & 0xff) << 16)
            | ((intid as u64 & 0xf) << 24)
            | (((mpidr >> 16) & 0xff) << 32)
            | (((mpidr >> 32) & 0xff) << 48);
        unsafe { asm!("msr s3_0_c12_c11_5, {}", "isb", in(reg) val) }; // ICC_SGI1R_EL1
    } else {
        let gicd = GICD.load(Ordering::Relaxed);
        if gicd != 0 {
            // Target-list filter 0b00 with an explicit CPU bitmask.
            let v = ((1u32 << (target & 7)) << 16) | intid;
            unsafe { core::ptr::write_volatile((gicd + 0xF00) as *mut u32, v) };
        }
    }
}

pub fn sgi_self(intid: u32) {
    if GIC_GEN.load(Ordering::Relaxed) == 3 {
        let mpidr: u64;
        unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack)) };
        let aff1 = (mpidr >> 8) & 0xff;
        let aff2 = (mpidr >> 16) & 0xff;
        let aff3 = (mpidr >> 32) & 0xff;
        let target = 1u64 << (mpidr & 0xf); // this core's Aff0 bit
        let val = target
            | (aff1 << 16)
            | ((intid as u64 & 0xf) << 24)
            | (aff2 << 32)
            | (aff3 << 48);
        unsafe { asm!("msr s3_0_c12_c11_5, {}", "isb", in(reg) val) }; // ICC_SGI1R_EL1
    } else {
        let gicd = GICD.load(Ordering::Relaxed);
        if gicd != 0 {
            // Target-list filter 0b10 = "the requesting core only".
            unsafe { core::ptr::write_volatile((gicd + 0xF00) as *mut u32, (2 << 24) | intid) };
        }
    }
}

/// SGI used to tell another core "you have work": its handler does
/// nothing, because the dispatch tail calls `maybe_preempt` anyway.
pub const RESCHED_SGI: u32 = 15;

fn resched_ipi() {}

/// Wire the reschedule IPI on the calling core and publish the kernel's
/// cross-core kick.
pub fn init_ipi() {
    irq_register(RESCHED_SGI as usize, resched_ipi);
    thyra_kernel::sched::set_ipi(|core| sgi_to(core, RESCHED_SGI));
}

/// Install the exception vectors. Separate from the interrupt controller
/// on purpose: a board being brought up before its GIC driver exists
/// still needs faults to report themselves, otherwise the first bug is a
/// silent hang with no evidence. Call this first in `kmain`.
pub fn init_cpu() {
    fault_stack_init(thyra_kernel::sched::core_id());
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

/// Size of one core's redistributor frame pair (RD_base + SGI_base).
const GICR_STRIDE: usize = 0x2_0000;

/// The GIC as seen by the CALLING core: private interrupts (SGIs, PPIs,
/// the timer) live in that core's own redistributor frame, so a
/// secondary enabling its timer through core 0's frame would arm
/// nothing and then sleep forever waiting for it.
fn gicv3() -> GicV3 {
    let core = thyra_kernel::sched::core_id();
    unsafe {
        GicV3::new(
            GICD.load(Ordering::Relaxed),
            GICR.load(Ordering::Relaxed) + core * GICR_STRIDE,
        )
    }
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
    thyra_kernel::sched::enter_irq();
    let iar = icc_iar0();
    let intid = iar & 0x3ff;
    if intid == timer_intid() {
        timer_rearm();
        // The generic timer is per-core, but the kernel's tick is one
        // clock: only core 0 advances it, while every core reschedules
        // (that is what makes a secondary preempt into work).
        if thyra_kernel::sched::core_id() == 0 {
            timer::tick();
        }
    } else if intid < SPURIOUS && run_handler(intid) {
        // Handled by a registered owner.
    } else if intid < SPURIOUS {
        kprintln!("\nspurious FIQ, intid {intid} with no handler: masking it");
        gicv3().disable(intid);
    }
    if intid < SPURIOUS {
        icc_eoir0(iar);
    }
    thyra_kernel::sched::exit_irq();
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

/// Unmask IRQs on this core (the trampoline's post-handover enable).
pub fn irq_unmask() {
    unsafe {
        asm!("msr daifclr, #2");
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
    // Mark handler context so a driver that releases a semaphore from
    // its ISR defers the switch to maybe_preempt (after EOI) instead of
    // switching here, and so a fault inside this handler is recognized
    // as unrecoverable rather than killing an innocent thread.
    thyra_kernel::sched::enter_irq();
    let v3 = GIC_GEN.load(Ordering::Relaxed) == 3;
    // v3 acknowledges through ICC_IAR1_EL1 rather than an MMIO register.
    let iar = if v3 { icc_iar1() } else { gic().ack() };
    let intid = iar & 0x3ff;
    if intid == timer_intid() {
        timer_rearm();
        // See the FIQ path: one kernel tick, driven by core 0 only.
        if thyra_kernel::sched::core_id() == 0 {
            timer::tick();
        }
    } else if intid < SPURIOUS && run_handler(intid) {
        // Handled by a registered owner.
    } else if intid < SPURIOUS {
        // No owner: report and mask, otherwise the source keeps
        // re-asserting and the CPU never leaves the handler.
        kprintln!("\nspurious IRQ, intid {intid} with no handler: masking it");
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
    // Leave handler context BEFORE the intended switch point, so the
    // one reschedule at the IRQ tail is not itself deferred.
    thyra_kernel::sched::exit_irq();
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
/// Stack the synchronous-fault handler runs on, one per core: the
/// faulting thread's own stack may be exactly what went wrong.
#[repr(align(16))]
struct FaultStack([u8; 4096 * MAX_CORES_A64]);
const MAX_CORES_A64: usize = 4;
static mut FAULT_STACK: FaultStack = FaultStack([0; 4096 * MAX_CORES_A64]);
/// Per-core fault-stack tops, indexed by TPIDR_EL1 (the core id) in the
/// vector stub. A single shared word was wrong on SMP: each core's
/// `fault_stack_init` overwrote it, so after bring-up every core faulted
/// onto the last-booted core's slot and two concurrent faults corrupted
/// each other's frames (review C5).
#[no_mangle]
static mut _THYRA_FAULT_STACK_TOPS: [usize; MAX_CORES_A64] = [0; MAX_CORES_A64];

/// Point this core's fault handling at its own stack slot.
fn fault_stack_init(core: usize) {
    unsafe {
        let core = core.min(MAX_CORES_A64 - 1);
        let base = core::ptr::addr_of_mut!(FAULT_STACK) as usize;
        let top = base + 4096 * (core + 1);
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!(_THYRA_FAULT_STACK_TOPS[core]),
            top & !15,
        );
    }
}

/// Synchronous fault at the current EL. Runs on the fault stack, so a
/// thread that overflowed into its guard page can be reported and
/// killed with the rest of the system still running: the same
/// containment policy as the Cortex-M ports.
#[no_mangle]
extern "C" fn aarch64_sync_fault(vector: u64, esr: u64, elr: u64, far: u64) -> ! {
    // A fault inside an IRQ handler cannot be recovered by killing a
    // thread: the interrupt is mid-flight and unacknowledged, so
    // switching away would leave its priority active in the GIC and
    // silence every equal-or-lower line for good (review C4). Park
    // with a distinct report instead of blaming whatever thread the
    // handler interrupted.
    let in_irq = thyra_kernel::sched::in_irq();
    kprintln!(
        "\n{} in thread '{}': esr {esr:#010x} (ec {:#04x}), elr {elr:#x}, far {far:#x}",
        if in_irq {
            "FATAL FAULT in IRQ handler"
        } else if thyra_kernel::sched::current_is_idle() {
            "FATAL FAULT"
        } else {
            "FAULT"
        },
        thyra_kernel::sched::current_name(),
        esr >> 26
    );
    let _ = vector;
    if in_irq || thyra_kernel::sched::current_is_idle() {
        // Nothing safe to fall back to.
        crate::park()
    }
    // Kill the offending thread and run someone else. This never
    // returns: the dying thread's registers are abandoned with it.
    thyra_kernel::sched::fault_exit_current()
}

#[no_mangle]
extern "C" fn aarch64_unhandled_exception(vector: u64, esr: u64, elr: u64, far: u64) -> ! {
    kprintln!(
        "\nFATAL EXCEPTION: vector {vector} ({}), esr {esr:#010x} (ec {:#04x}), elr {elr:#x}, far {far:#x}",
        VECTOR_NAMES[(vector as usize).min(15)],
        esr >> 26
    );
    crate::park()
}
