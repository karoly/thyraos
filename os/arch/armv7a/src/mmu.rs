//! Translation tables of our own, on ARMv7-A.
//!
//! Until now this arch inherited whatever mapping the previous boot
//! stage left, which works only while there *is* a previous stage that
//! built one, and only while its choices happen to suit us. Neither
//! holds in general: a board where ThyraOS is first after the ROM has
//! no inherited table at all, and the pico's U-Boot, where there is
//! one, maps DRAM **non-shareable**, which is precisely the attribute
//! two cores cannot share memory under. Read off that board: the block
//! covering the kernel is `0x8080_0449`, and bits [9:8] of it are zero.
//!
//! These are long descriptors (LPAE), which is also what that board's
//! U-Boot uses. Matching the inherited format is deliberate. Switching
//! `TTBR0` within one format is an ordinary operation; flipping
//! `TTBCR.EAE` underneath a running core changes how every outstanding
//! translation is interpreted, and there is no reason to take that risk
//! for a table being replaced wholesale anyway.
//!
//! The map is deliberately coarse and total. Four 1 GiB entries cover
//! the 32-bit space; the gigabyte holding DRAM is split into 2 MiB
//! blocks so the RAM inside it can differ from the rest. Memory the
//! board declares as RAM becomes Normal write-back, write-allocate,
//! **inner shareable**; everything else is Device and execute-never.
//! Covering the whole space with no holes means no peripheral can be
//! left out by an incomplete list.
//!
//! The mapping is identity, which is what makes the switch safe: the
//! code doing the switching is mapped the same way before and after, so
//! the MMU never has to be turned off. That matters more here than it
//! looks. With the MMU off, ARMv7-A treats all memory as
//! Strongly-Ordered, where `LDREX`/`STREX` is UNPREDICTABLE, and every
//! Rust atomic compiles to exactly that.

use core::arch::asm;
use core::ptr::{addr_of, addr_of_mut};

const GIB: usize = 1024 * 1024 * 1024;
const TWO_MIB: usize = 2 * 1024 * 1024;

/// Long-descriptor bits, level 1 and 2 alike.
const BLOCK: u64 = 0b01;
const TABLE: u64 = 0b11;
const AP_RW: u64 = 0b01 << 6; // read/write, any privilege
const SH_INNER: u64 = 0b11 << 8;
const AF: u64 = 1 << 10; // accessed; without it every access faults
const XN: u64 = 1 << 54;

/// `MAIR0` attribute slots this file uses.
const ATTR_DEVICE: u64 = 0 << 2;
const ATTR_NORMAL: u64 = 1 << 2;
const ATTR_NC: u64 = 2 << 2;

/// attr0 Device-nGnRnE, attr1 Normal write-back write-allocate,
/// attr2 Normal non-cacheable.
const MAIR0: u32 = 0x0044_ff00;

/// Four entries of 1 GiB each cover a 32-bit space, and the table must
/// be aligned to its own size.
#[repr(C, align(32))]
struct Level1([u64; 4]);

/// The gigabyte holding DRAM, at 2 MiB granularity. A 512-entry table
/// is 4 KiB and must be aligned to it.
#[repr(C, align(4096))]
struct Level2([u64; 512]);

static mut L1: Level1 = Level1([0; 4]);
static mut L2: Level2 = Level2([0; 512]);

/// Where the table lives, published so a secondary core can adopt the
/// same one rather than build its own. Zero until we own a table.
static mut TTBR0: u32 = 0;

/// Build the table and switch to it, live.
///
/// Everything outside `dram` is Device, which is the safe default:
/// treating RAM as Device only makes it slow, while treating a
/// peripheral as Normal lets the core cache, reorder and speculate
/// against it.
///
/// `uncached` names a window inside `dram` to map Normal
/// **non-cacheable**, for memory shared with a core outside this
/// coherency domain: a companion MCU sees DRAM directly, so anything
/// this core caches is a message the peer never receives. Normal and
/// not Device, because `LDREX`/`STREX` is UNPREDICTABLE on Device
/// memory and a shared ring's indices are atomics. It must be whole
/// 2 MiB blocks, since that is the granularity an attribute has here.
///
/// # Safety
/// Call once, on the boot core, before any secondary is started.
pub unsafe fn take_over(dram_base: usize, dram_len: usize, uncached: Option<(usize, usize)>) {
    let l1 = &mut *addr_of_mut!(L1);
    let l2 = &mut *addr_of_mut!(L2);

    // The gigabyte DRAM starts in gets the fine-grained table; the
    // other three are one Device block each.
    let dram_gib = dram_base / GIB;
    let l2_ptr = l2.0.as_ptr() as u64;
    for (i, e) in l1.0.iter_mut().enumerate() {
        *e = if i == dram_gib {
            l2_ptr | TABLE
        } else {
            ((i * GIB) as u64) | AF | AP_RW | ATTR_DEVICE | XN | BLOCK
        };
    }

    for (j, e) in l2.0.iter_mut().enumerate() {
        let pa = dram_gib * GIB + j * TWO_MIB;
        // A partially covered block stays Device. One block cannot have
        // two attributes, and guessing the generous way would map a
        // peripheral as cacheable.
        let covers = |(base, len): (usize, usize)| pa >= base && pa + TWO_MIB <= base + len;
        let normal = covers((dram_base, dram_len));
        let shared = uncached.is_some_and(covers);
        *e = (pa as u64)
            | AF
            | AP_RW
            | BLOCK
            | match (shared, normal) {
                // Checked first: the window is inside DRAM, so it would
                // otherwise be swallowed by the cacheable case.
                (true, _) => SH_INNER | ATTR_NC | XN,
                (_, true) => SH_INNER | ATTR_NORMAL,
                _ => ATTR_DEVICE | XN,
            };
    }

    // The A7 joins the coherency domain only in SMP mode, and its
    // manual is explicit that this must be set before the caches and
    // MMU are enabled. On a core that already has them on, setting it
    // now is what makes the shareable attribute mean anything.
    set_smp_mode();

    // The walker reads these through the caches, so they have to be in
    // memory before the first walk.
    crate::dcache_clean(l1.0.as_ptr() as usize, core::mem::size_of::<Level1>());
    crate::dcache_clean(l2.0.as_ptr() as usize, core::mem::size_of::<Level2>());

    // Everything cached so far was cached under the old attributes.
    // Overlapping attributes for one location are architecturally
    // unpredictable, so nothing may survive the change.
    dcache_clean_invalidate_all();

    let base = l1.0.as_ptr() as u32;
    TTBR0 = base;
    apply(base);
}

/// Put this core in SMP mode, so its caches take part in coherency.
pub fn set_smp_mode() {
    // SAFETY: ACTLR is per-core state; this only sets the SMP bit.
    unsafe {
        let mut actlr: u32;
        asm!("mrc p15, 0, {}, c1, c0, 1", out(reg) actlr);
        asm!("mcr p15, 0, {}, c1, c0, 1", in(reg) actlr | (1 << 6));
        asm!("dsb", "isb");
    }
}

/// Point this core at `ttbr0` and turn the MMU and caches on.
///
/// Shared by the boot core's switch and by a secondary adopting the
/// same table, so the two can never drift apart.
///
/// # Safety
/// `ttbr0` must name a table that maps the calling code identically to
/// however it is mapped now.
pub unsafe fn apply(ttbr0: u32) {
    asm!("mcr p15, 0, {}, c10, c2, 0", in(reg) MAIR0); // MAIR0
    asm!("mcr p15, 0, {}, c10, c2, 1", in(reg) 0u32); // MAIR1: unused

    // EAE, T0SZ = 0 so TTBR0 covers the whole space, and the walk
    // itself cacheable and inner shareable so another core sees the
    // same table the same way.
    let ttbcr: u32 = (1 << 31) | (0b11 << 12) | (0b01 << 10) | (0b01 << 8);
    asm!("mcr p15, 0, {}, c2, c0, 2", in(reg) ttbcr);
    // TTBR0 is 64-bit under LPAE; the high half is zero on a 32-bit PA.
    asm!("mcrr p15, 0, {}, {}, c2", in(reg) ttbr0, in(reg) 0u32);
    asm!("isb");

    // Nothing the core remembers about addresses is valid now.
    asm!("mcr p15, 0, {}, c8, c7, 0", in(reg) 0u32); // TLBIALL
    asm!("mcr p15, 0, {}, c7, c5, 6", in(reg) 0u32); // BPIALL
    asm!("mcr p15, 0, {}, c7, c5, 0", in(reg) 0u32); // ICIALLU
    asm!("dsb", "isb");

    let mut sctlr: u32;
    asm!("mrc p15, 0, {}, c1, c0, 0", out(reg) sctlr);
    sctlr |= (1 << 0) | (1 << 2) | (1 << 12); // M | C | I
    asm!("mcr p15, 0, {}, c1, c0, 0", in(reg) sctlr);
    asm!("dsb", "isb");
}

/// `TTBR0` as the hardware holds it, whether the MMU is on, and whether
/// long descriptors are in use.
pub fn live() -> (u32, bool, bool) {
    // SAFETY: reading this core's own system registers.
    unsafe {
        let sctlr: u32;
        let ttbcr: u32;
        let ttbr0: u32;
        asm!("mrc p15, 0, {}, c1, c0, 0", out(reg) sctlr, options(nomem, nostack));
        asm!("mrc p15, 0, {}, c2, c0, 2", out(reg) ttbcr, options(nomem, nostack));
        asm!("mrc p15, 0, {}, c2, c0, 0", out(reg) ttbr0, options(nomem, nostack));
        (ttbr0, sctlr & 1 != 0, ttbcr & (1 << 31) != 0)
    }
}

/// The descriptor the hardware would use for `va`, walked out of
/// whatever table `TTBR0` names right now.
///
/// This is the honest way to ask what the mapping is, rather than what
/// this file believes it set: asking found the inherited table to be
/// LPAE when the first version of this code assumed short descriptors,
/// and reported nonsense with great confidence. `None` when the MMU is
/// off, when the format is not LPAE, or when the walk hits nothing.
pub fn descriptor_for(va: usize) -> Option<u64> {
    let (ttbr0, on, lpae) = live();
    if !on || !lpae {
        return None;
    }
    let l1 = (ttbr0 & !0x1f) as usize;
    // SAFETY: walking the same table the hardware walks, by the same
    // indices, reading only entries the format defines.
    unsafe {
        let e1 = core::ptr::read_volatile((l1 + (va >> 30) * 8) as *const u64);
        match e1 & 0b11 {
            0b01 => Some(e1), // a 1 GiB block: the walk ends here
            0b11 => {
                let l2 = (e1 & 0x0000_ffff_ffff_f000) as usize;
                let e2 = core::ptr::read_volatile((l2 + ((va >> 21) & 0x1ff) * 8) as *const u64);
                (e2 & 0b11 != 0).then_some(e2)
            }
            _ => None,
        }
    }
}

/// Whether a long descriptor says inner or outer shareable.
pub fn is_shareable(descriptor: u64) -> bool {
    (descriptor >> 8) & 0b11 != 0
}

/// What a long descriptor's `AttrIndx` names, in this file's `MAIR0`.
pub fn attr_name(descriptor: u64) -> &'static str {
    match (descriptor >> 2) & 0b111 {
        0 => "Device",
        1 => "Normal cacheable",
        2 => "Normal non-cacheable",
        n => {
            let _ = n;
            "unknown attribute"
        }
    }
}

/// The table the boot core established, for a secondary to adopt.
pub fn ttbr0() -> u32 {
    // SAFETY: written once by `take_over` before any secondary runs.
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(TTBR0)) }
}

/// Whether this core is running under a table we built.
pub fn owned() -> bool {
    ttbr0() != 0
}

/// Push the table, and the pointer to it, out to DRAM.
///
/// A core released from reset reads both with its own caches off, so
/// it sees DRAM and not this core's dirty lines. `take_over` writes
/// `TTBR0` after its full clean, so that one word in particular is
/// still sitting in cache when a secondary would need it, and a
/// secondary that read it as zero would carry on with its MMU off and
/// hang on the first atomic.
pub fn publish() {
    crate::dcache_clean(addr_of!(TTBR0) as usize, core::mem::size_of::<u32>());
    crate::dcache_clean(addr_of!(L1) as usize, core::mem::size_of::<Level1>());
    crate::dcache_clean(addr_of!(L2) as usize, core::mem::size_of::<Level2>());
}

extern "C" {
    /// Clean and invalidate every data cache level, by set and way.
    /// Written in assembly because the set/way walk needs more free
    /// registers than an `asm!` block can promise.
    fn _thyra_dcache_clean_inv_all();
    /// Invalidate the level 1 data cache, and nothing below it.
    fn _thyra_l1_dcache_inv();
}

unsafe fn dcache_clean_invalidate_all() {
    _thyra_dcache_clean_inv_all();
}

/// Invalidate this core's own level 1 data cache, discarding whatever
/// it holds.
///
/// What a core's caches hold out of reset is UNKNOWN, and enabling
/// them with a stale valid line present lets that line hit. Cleaning
/// is the wrong instrument for the same reason: it would write those
/// unknown bytes out over DRAM.
///
/// **Level 1 only.** The obvious version of this walks every level the
/// CLIDR reports, which is what the boot core does, and on an MPCore
/// that reaches the L2 the cores share. A secondary doing it discards
/// the primary's dirty L2 lines: on this board the device registry
/// went empty the moment core 1 came up, because the writes that
/// registered the eMMC were still sitting in L2 and core 1 threw them
/// away. A core may only invalidate what belongs to it alone.
///
/// # Safety
/// Every line in this core's L1 data cache is lost.
pub unsafe fn l1_dcache_invalidate() {
    _thyra_l1_dcache_inv();
}

core::arch::global_asm!(
    ".section .text, \"ax\"",
    ".global _thyra_dcache_clean_inv_all",
    "_thyra_dcache_clean_inv_all:",
    "  push {{r4-r11, lr}}",
    "  dmb",
    "  mrc p15, 1, r0, c0, c0, 1",   // CLIDR
    "  ands r3, r0, #0x7000000",     // level of coherency
    "  mov r3, r3, lsr #23",         // times two: two bits per level
    "  beq 5f",
    "  mov r10, #0",
    "1:",                            // for each level
    "  add r2, r10, r10, lsr #1",
    "  mov r1, r0, lsr r2",
    "  and r1, r1, #7",              // this level's cache type
    "  cmp r1, #2",
    "  blt 4f",                      // no data cache at this level
    "  mcr p15, 2, r10, c0, c0, 0",  // CSSELR
    "  isb",
    "  mrc p15, 1, r1, c0, c0, 0",   // CCSIDR
    "  and r2, r1, #7",
    "  add r2, r2, #4",              // log2 of the line size
    "  ldr r4, =0x3ff",
    "  ands r4, r4, r1, lsr #3",     // ways - 1
    "  clz r5, r4",                  // bit position of the way field
    "  ldr r7, =0x7fff",
    "  ands r7, r7, r1, lsr #13",    // sets - 1
    "2:",                            // for each set
    "  mov r9, r4",
    "3:",                            // for each way
    "  orr r11, r10, r9, lsl r5",
    "  orr r11, r11, r7, lsl r2",
    "  mcr p15, 0, r11, c7, c14, 2", // DCCISW
    "  subs r9, r9, #1",
    "  bge 3b",
    "  subs r7, r7, #1",
    "  bge 2b",
    "4:",
    "  add r10, r10, #2",
    "  cmp r3, r10",
    "  bgt 1b",
    "5:",
    "  mov r10, #0",
    "  mcr p15, 2, r10, c0, c0, 0",  // CSSELR back to level 0
    "  dsb",
    "  isb",
    "  pop {{r4-r11, lr}}",
    "  bx lr",
);

// Level 1 only: CSSELR is set to level 0 explicitly rather than walking
// the levels the CLIDR reports, because the next level down is shared
// with the other core.
core::arch::global_asm!(
    ".section .text, \"ax\"",
    ".global _thyra_l1_dcache_inv",
    "_thyra_l1_dcache_inv:",
    "  push {{r4-r8, lr}}",
    "  dmb",
    "  mov r0, #0",
    "  mcr p15, 2, r0, c0, c0, 0",   // CSSELR: level 0, data cache
    "  isb",
    "  mrc p15, 1, r0, c0, c0, 0",   // CCSIDR for that level
    "  and r1, r0, #7",
    "  add r1, r1, #4",              // log2 of the line size
    "  ldr r2, =0x3ff",
    "  and r2, r2, r0, lsr #3",      // ways - 1
    "  clz r3, r2",                  // bit position of the way field
    "  ldr r4, =0x7fff",
    "  and r4, r4, r0, lsr #13",     // sets - 1
    "8:",                            // for each set
    "  mov r5, r2",
    "9:",                            // for each way
    "  lsl r6, r5, r3",
    "  orr r6, r6, r4, lsl r1",
    "  mcr p15, 0, r6, c7, c6, 2",   // DCISW
    "  subs r5, r5, #1",
    "  bge 9b",
    "  subs r4, r4, #1",
    "  bge 8b",
    "  dsb",
    "  isb",
    "  pop {{r4-r8, lr}}",
    "  bx lr",
);
