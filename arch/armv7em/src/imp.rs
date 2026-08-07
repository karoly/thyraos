//! The real ARMv7E-M implementation (compiled only for thumbv7em targets).
//!
//! Cortex-M needs no boot assembly at all: hardware loads SP from vector
//! slot 0 and jumps to slot 1, and exception handlers use the plain C ABI
//! (the core stacks r0-r3/r12/lr/pc/xPSR itself). `reset` is ordinary Rust
//! that initializes .data/.bss and calls the platform's `kmain`.

use core::arch::{asm, global_asm};
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

use thyra_kernel::{kprintln, timer};

// PendSV performs every context switch (deferred model): it stacks the
// callee-saved registers the hardware didn't, asks the scheduler to swap
// stack pointers, and unstacks the other thread. r3 is pushed only to keep
// the stack 8-aligned for the AAPCS call into Rust. IRQs are masked across
// the swap because SysTick could otherwise reschedule mid-swap.
#[cfg(not(feature = "v8m"))]
global_asm!(
    r#"
    .syntax unified
    .section .text._thyra_pendsv, "ax"
    .global _thyra_pendsv
    .type _thyra_pendsv, %function
    .thumb_func
_thyra_pendsv:
    cpsid   i
    push    {{r3-r11, lr}}
    mov     r0, sp
    bl      _thyra_armv7em_swap
    mov     sp, r0
    pop     {{r3-r11, lr}}
    cpsie   i
    bx      lr
"#
);

// ARMv8-M: same swap, plus the incoming thread's hardware stack limit.
// MSPLIM is armed only AFTER sp already points into the new stack (a
// limit above the live sp would fault immediately), and the wrapper
// clears it before returning so the switch itself can never trip it.
// `bl` clobbers lr and r0-r3, all restored by the pop and the
// hardware unstack that follow.
#[cfg(feature = "v8m")]
global_asm!(
    r#"
    .syntax unified
    .section .text._thyra_pendsv, "ax"
    .global _thyra_pendsv
    .type _thyra_pendsv, %function
    .thumb_func
_thyra_pendsv:
    cpsid   i
    push    {{r3-r11, lr}}
    mov     r0, sp
    bl      _thyra_armv7em_swap
    mov     sp, r0
    bl      _thyra_armv8m_arm_msplim
    pop     {{r3-r11, lr}}
    cpsie   i
    bx      lr
"#
);

/// Arm MSPLIM just above the running thread's stack base, so any push
/// past the end traps as a UsageFault (STKOF) instead of silently
/// running into whatever lies below. This is the ARMv8-M answer to the
/// MPU stack guard, and unlike MPU regions it covers every thread: the
/// Cortex-M33 has only 8 regions, which left slot 8 onward (swtimer and
/// friends) unguarded, and an overflow there corrupted MSP and locked
/// the core up hard.
#[cfg(feature = "v8m")]
#[no_mangle]
extern "C" fn _thyra_armv8m_arm_msplim() {
    let base = thyra_kernel::sched::current_stack_base();
    // Slot 0 (the boot/idle context) has no tracked stack: leave the
    // limit disabled rather than guessing.
    let limit = if base == 0 { 0 } else { (base + 32) as u32 & !7 };
    unsafe { asm!("msr msplim, {}", in(reg) limit, options(nomem, nostack)) };
}

extern "C" {
    fn _thyra_pendsv();
}

#[no_mangle]
extern "C" fn _thyra_armv7em_swap(cur_sp: *mut u8) -> *mut u8 {
    // Drop the outgoing thread's stack limit first: between here and
    // the handler arming the new one, sp crosses from one stack to
    // another and must not trip a stale limit.
    #[cfg(feature = "v8m")]
    unsafe {
        asm!("msr msplim, {}", in(reg) 0u32, options(nomem, nostack));
    }
    thyra_kernel::sched::pendsv_swap(cur_sp)
}

// ---- Vector table ----------------------------------------------------------

union Vector {
    #[allow(dead_code)] // read by hardware, not by Rust
    handler: unsafe extern "C" fn(),
}
unsafe impl Sync for Vector {}

impl Copy for Vector {}
impl Clone for Vector {
    fn clone(&self) -> Self {
        *self
    }
}

extern "C" {
    // All provided by the platform linker script.
    static mut __bss_start: u8;
    static mut __bss_end: u8;
    static mut __data_start: u8;
    static mut __data_end: u8;
    static __data_load: u8;
}

// Slot 0 (initial SP) is a linker symbol, which a Rust const initializer
// can't hold, so the platform linker script assembles the table:
// LONG(__stack_top), then these two statics in order. Same scheme as
// cortex-m-rt's link.x.

#[link_section = ".vector_table.reset"]
#[export_name = "_reset_vector"]
#[used]
static RESET_VECTOR: unsafe extern "C" fn() -> ! = reset;

/// Architectural exception slots 2..=15 (NMI..SysTick).
#[link_section = ".vector_table.exceptions"]
#[export_name = "_exception_vectors"]
#[used]
static EXCEPTIONS: [Vector; 14] = {
    // Index i covers exception i+2 (2 = NMI … 15 = SysTick). Every slot
    // has a real handler: faults recover per-thread, everything else
    // reports itself by name instead of hanging in a silent loop.
    let mut v = [Vector { handler: unhandled }; 14];
    v[1] = Vector { handler: _thyra_hardfault }; // 3 HardFault
    v[2] = Vector { handler: _thyra_memmanage }; // 4 MemManage
    v[3] = Vector { handler: _thyra_busfault }; // 5 BusFault
    v[4] = Vector { handler: _thyra_usagefault }; // 6 UsageFault
    v[12] = Vector { handler: _thyra_pendsv }; // 14 PendSV
    v[13] = Vector { handler: systick }; // 15 SysTick
    v
};

/// Names for every architectural exception number (index = number).
const EXC_NAMES: [&str; 16] = [
    "thread", "Reset", "NMI", "HardFault", "MemManage", "BusFault",
    "UsageFault", "reserved7", "reserved8", "reserved9", "reserved10",
    "SVCall", "DebugMonitor", "reserved13", "PendSV", "SysTick",
];

/// The exception number currently being serviced (IPSR).
fn active_exception() -> usize {
    let ipsr: u32;
    unsafe {
        asm!("mrs {}, ipsr", out(reg) ipsr, options(nomem, nostack));
    }
    (ipsr & 0x1ff) as usize
}

/// How many NVIC interrupt lines the vector table covers (STM32H745 uses
/// up to IRQ 40 today; XMC4700 lines run past 100). Grows on demand.
pub const NUM_IRQS: usize = 150; // the H745's NVIC has 150 lines (HSEM sits at 125/126)

/// NVIC interrupt slots (exceptions 16..). Every slot funnels into
/// [`irq_dispatch`], which reads the active number from IPSR; no per-IRQ
/// assembly stubs needed.
#[link_section = ".vector_table.interrupts"]
#[export_name = "_irq_vectors"]
#[used]
static IRQ_VECTORS: [Vector; NUM_IRQS] = [Vector { handler: irq_dispatch }; NUM_IRQS];

static IRQ_HANDLERS: [core::sync::atomic::AtomicUsize; NUM_IRQS] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const Z: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    [Z; NUM_IRQS]
};

/// Install a handler for NVIC interrupt `irq` (also unmasks it).
pub fn irq_register(irq: usize, handler: fn()) {
    IRQ_HANDLERS[irq].store(handler as usize, core::sync::atomic::Ordering::Release);
    irq_enable(irq);
}

const NVIC_ISER: usize = 0xE000_E100;

pub fn irq_enable(irq: usize) {
    unsafe {
        write_volatile(
            (NVIC_ISER + 4 * (irq / 32)) as *mut u32,
            1 << (irq % 32),
        );
    }
}

const NVIC_ICER: usize = 0xE000_E180;

unsafe extern "C" fn irq_dispatch() {
    let irq = active_exception() - 16;
    let raw = IRQ_HANDLERS
        .get(irq)
        .map(|h| h.load(core::sync::atomic::Ordering::Acquire))
        .unwrap_or(0);
    if raw != 0 {
        // SAFETY: stored from a valid `fn()` in `irq_register`.
        let handler: fn() = core::mem::transmute(raw);
        handler();
    } else {
        // Nobody owns this line. Returning would just re-enter forever
        // (the peripheral still asserts), so report it and mask the line:
        // one diagnostic beats a livelock, and the rest of the system
        // keeps running.
        kprintln!("\nspurious IRQ {irq} with no handler; masking that line");
        write_volatile(
            (NVIC_ICER + 4 * (irq / 32)) as *mut u32,
            1 << (irq % 32),
        );
    }
    // Handlers commonly wake threads; act on it before returning.
    thyra_kernel::sched::maybe_preempt();
}

/// Default handler for any vector without a dedicated one. Reports what
/// fired; a silent `loop {}` here gives no diagnostic, as the
/// UsageFault that had no handler proved.
unsafe extern "C" fn unhandled() {
    let n = active_exception();
    match n {
        0..=15 => kprintln!("\nUNHANDLED EXCEPTION {n} ({})", EXC_NAMES[n]),
        _ => kprintln!("\nUNHANDLED INTERRUPT (NVIC IRQ {})", n - 16),
    }
    crate::park()
}

// ---- Boot ------------------------------------------------------------------

#[no_mangle]
unsafe extern "C" fn reset() -> ! {
    extern "C" {
        fn kmain() -> !;
    }

    // Zero .bss.
    let mut b = addr_of_mut!(__bss_start);
    let bss_end = addr_of_mut!(__bss_end);
    while b < bss_end {
        write_volatile(b, 0);
        b = b.add(1);
    }

    // Copy .data from its flash load address.
    let mut d = addr_of_mut!(__data_start);
    let data_end = addr_of_mut!(__data_end);
    let mut l = addr_of!(__data_load);
    while d < data_end {
        write_volatile(d, read_volatile(l));
        d = d.add(1);
        l = l.add(1);
    }

    kmain()
}

// ---- Timer + faults --------------------------------------------------------

const SYST_CSR: usize = 0xE000_E010;
const SYST_RVR: usize = 0xE000_E014;
const SYST_CVR: usize = 0xE000_E018;
const CSR_ENABLE_TICKINT_CPUCLK: u32 = 0b111;

const SCB_CFSR: usize = 0xE000_ED28;

const SCB_CCR: usize = 0xE000_ED14;
const SCB_VTOR: usize = 0xE000_ED08;
const CCR_UNALIGN_TRP: u32 = 1 << 3;

/// Put the core in a known state: point VTOR at our vector table and
/// establish CCR policy instead of inheriting the vendor boot ROM's.
///
/// **Call this first in `kmain`, before any other Rust code.** Infineon's
/// XMC ROM enables `UNALIGN_TRP`, so the unaligned accesses LLVM freely
/// emits for ARMv7-M (`memcpy`, slice copies, formatting) fault instantly;
/// ST's ROM leaves it clear. Doing this late means whichever code runs
/// first decides whether the board boots.
pub fn init_cpu(vector_table: usize) {
    unsafe {
        write_volatile(SCB_VTOR as *mut u32, vector_table as u32);
        // Take MemManage/BusFault/UsageFault as themselves rather than
        // escalating everything to HardFault: the reports name the actual
        // cause, and each still recovers per-thread.
        let shcsr = read_volatile(SCB_SHCSR as *const u32);
        write_volatile(SCB_SHCSR as *mut u32, shcsr | (0b111 << 16));
        let ccr = read_volatile(SCB_CCR as *const u32);
        write_volatile(SCB_CCR as *mut u32, ccr & !CCR_UNALIGN_TRP);
        asm!("dsb", "isb");
    }
}

/// Arm SysTick at [`timer::TICK_HZ`] from the CPU clock.
pub fn init_irqs_and_timer(cpu_hz: u32) {
    unsafe {
        write_volatile(SYST_RVR as *mut u32, cpu_hz / timer::TICK_HZ as u32 - 1);
        write_volatile(SYST_CVR as *mut u32, 0);
        write_volatile(SYST_CSR as *mut u32, CSR_ENABLE_TICKINT_CPUCLK);
    }
}

/// Sleep until the next interrupt.
pub fn wait_for_interrupt() {
    unsafe {
        asm!("wfi", options(nomem, nostack));
    }
}

const SCB_ICSR: usize = 0xE000_ED04;
const ICSR_PENDSVSET: u32 = 1 << 28;

/// Mask IRQs via PRIMASK, returning the previous value.
pub fn irq_save() -> usize {
    let primask: u32;
    unsafe {
        asm!("mrs {}, primask", "cpsid i", out(reg) primask);
    }
    primask as usize
}

pub fn irq_restore(flags: usize) {
    unsafe {
        asm!("msr primask, {}", in(reg) flags as u32);
    }
}

/// Build the initial PendSV-shaped frame for a fresh thread: a software
/// frame (r3-r11, EXC_RETURN) under a fabricated hardware exception frame
/// (r0 = arg, pc = entry, xPSR = Thumb). The thread starts life by being
/// "returned to" from PendSV.
///
/// # Safety
/// `top` must be the 8-aligned top of an exclusively-owned stack.
pub unsafe fn init_stack(top: *mut u8, entry: extern "C" fn(usize), arg: usize) -> *mut u8 {
    extern "C" {
        fn _thyra_task_exit() -> !;
    }
    const EXC_RETURN_THREAD_MSP: u32 = 0xFFFF_FFF9;
    let frame = ((top as usize & !7) - 72) as *mut u32;
    for i in 0..18 {
        frame.add(i).write(0);
    }
    frame.add(9).write(EXC_RETURN_THREAD_MSP); // sw frame: lr
    frame.add(10).write(arg as u32); // hw frame: r0
    // hw frame lr: a returning entry "returns" into the exit path (the
    // Thumb bit stays set here, unlike pc below).
    frame.add(15).write(_thyra_task_exit as *const () as usize as u32);
    frame.add(16).write(entry as usize as u32 & !1); // hw frame: pc
    frame.add(17).write(0x0100_0000); // hw frame: xPSR (Thumb bit)
    frame as *mut u8
}

/// Deferred model: ignore the arguments and pend PendSV; the actual swap
/// asks [`thyra_kernel::sched::pendsv_swap`] once the exception fires.
///
/// # Safety
/// Only meaningful after `sched::init`; the scheduler upholds the rest.
pub unsafe fn context_switch(_save: *mut *mut u8, _load: *mut u8) {
    write_volatile(SCB_ICSR as *mut u32, ICSR_PENDSVSET);
    asm!("dsb", "isb");
}

unsafe extern "C" fn systick() {
    timer::tick();
    // A reschedule request pends PendSV, which tail-chains after us.
    thyra_kernel::sched::maybe_preempt();
}

const MPU_RNR: usize = 0xE000_ED98;
const MPU_RBAR: usize = 0xE000_ED9C;
const MPU_RASR: usize = 0xE000_EDA0; // v7-M region attr/size (v8-M: RLAR, same address)
const MPU_CTRL: usize = 0xE000_ED94;
const SCB_SHCSR: usize = 0xE000_ED24;
const SCB_MMFAR: usize = 0xE000_ED34;

const MPU_TYPE: usize = 0xE000_ED90;

/// Arm a no-access MPU region at a task stack's base: overflow faults
/// at the boundary instead of silently corrupting the neighbor.
/// Region number = TCB slot; region 0 stays with the platform (the M7
/// uses it to un-cache the shared IPC SRAM). How many regions exist is
/// the silicon's word, not an assumption: MPU_TYPE.DREGION is 16 on
/// the Cortex-M7, 8 on the M4. Assuming the smaller count leaves every
/// thread past slot 7 unguarded on the M7, so an overflow there runs
/// through the whole stack into whatever follows it.
pub fn protect_stack(slot: usize, base: *mut u8, _len: usize) {
    // ARMv8-M guards stacks with MSPLIM instead, armed on every context
    // switch (see `_thyra_armv8m_arm_msplim`). That covers EVERY thread,
    // where MPU regions run out: the Cortex-M33 has 8, so slot 8 onward
    // (swtimer and friends) would sit unguarded, and an overflow there
    // corrupted MSP and locked the core up hard instead of killing one
    // thread. Nothing to do here.
    #[cfg(feature = "v8m")]
    {
        let _ = (slot, base);
        return;
    }
    #[allow(unreachable_code)]
    let dregion = (unsafe { read_volatile(MPU_TYPE as *const u32) } >> 8 & 0xFF) as usize;
    if slot == 0 {
        return;
    }
    if slot >= dregion {
        // Unguarded is a fact worth hearing about, not a silent hole.
        thyra_kernel::kprintln!("stack guard: out of MPU regions ({dregion}) for slot {slot}");
        return;
    }
    unsafe {
        write_volatile(MPU_RNR as *mut u32, slot as u32);
        write_volatile(MPU_RBAR as *mut u32, base as u32 & !255);
        // ENABLE | SIZE=7 (2^8 = 256 B) | AP=000 (no access, even
        // privileged) | XN: any touch inside the guard traps, and the
        // guard is wider than any plausible single stack frame so an
        // overflow can't stride across it into the neighbor below.
        write_volatile(MPU_RASR as *mut u32, 1 | (7 << 1) | (1 << 28));
        // MPU on with the default background map (idempotent; the M4
        // image has no other MPU user).
        write_volatile(MPU_CTRL as *mut u32, 1 | (1 << 2));
        // Take guard hits as MemManage (clear report) not HardFault.
        write_volatile(
            SCB_SHCSR as *mut u32,
            read_volatile(SCB_SHCSR as *const u32) | (1 << 16),
        );
        asm!("dsb", "isb");
    }
}

/// Disarm the guard for a freed slot (see the kernel's reap paths):
/// the region number is the slot, so one RASR clear does it.
pub fn unprotect_stack(slot: usize) {
    // Clearing the region's enable bit works the same on v7-M (RASR)
    // and v8-M (RLAR): both live at this address, bit 0 is enable.
    let dregion = (unsafe { read_volatile(MPU_TYPE as *const u32) } >> 8 & 0xFF) as usize;
    if slot == 0 || slot >= dregion {
        return;
    }
    unsafe {
        write_volatile(MPU_RNR as *mut u32, slot as u32);
        write_volatile(MPU_RASR as *mut u32, 0);
        asm!("dsb", "isb");
    }
}

/// Disarm every guard region whose base falls inside [addr, addr+len):
/// memory that changes owner (the app pool hands blocks back and the
/// loader zeroes them) must carry no stale guard, whatever slot armed
/// it. Belt-and-braces next to `unprotect_stack`, which depends on
/// slot bookkeeping being exactly right.
pub fn unprotect_range(addr: usize, len: usize) {
    // RBAR base field and the enable bit read the same on v7-M and v8-M.
    let dregion = (unsafe { read_volatile(MPU_TYPE as *const u32) } >> 8 & 0xFF) as usize;
    for region in 1..dregion {
        unsafe {
            write_volatile(MPU_RNR as *mut u32, region as u32);
            let rbar = read_volatile(MPU_RBAR as *const u32) as usize & !31;
            let enabled = read_volatile(MPU_RASR as *const u32) & 1 != 0;
            if enabled && rbar >= addr && rbar < addr + len {
                write_volatile(MPU_RASR as *mut u32, 0);
            }
        }
    }
    unsafe { asm!("dsb", "isb") };
}

// MemManage recovery: a tiny shim hands the Rust handler the exception
// frame pointer; the handler rewrites the stacked PC so the faulting
// thread "returns" into the kernel's thread-exit path instead of retrying
// the faulting instruction. The thread dies cleanly (joiners wake, slot
// reapable); everything else keeps running.
// Fault entry shims. Crucial detail: MSP may point into (or below) a
// no-access guard region when a stack overflow faults; if the handler
// itself pushed there, the core would LOCK UP. So the very first thing is
// to move MSP onto a dedicated handler stack; only then run Rust. The
// handler returns the MSP to resume with (a fabricated frame that lands
// the dying thread in the kernel's exit path on a second, separate
// stack); unrecoverable cases never return. EXC_RETURN rides in r4; the
// interrupted thread is being killed, so clobbering its r4 is fine.
global_asm!(
    r#"
    .syntax unified
    .section .text._thyra_faults, "ax"
    .global _thyra_memmanage
    .global _thyra_hardfault
    .global _thyra_busfault
    .global _thyra_usagefault
    .type _thyra_memmanage, %function
    .type _thyra_hardfault, %function
    .type _thyra_busfault, %function
    .type _thyra_usagefault, %function
    .thumb_func
_thyra_memmanage:
    mov     r4, lr
    ldr     r0, =_THYRA_FAULT_HANDLER_STACK + 1024
    msr     msp, r0
    bl      _thyra_memmanage_rust
    msr     msp, r0
    bx      r4
    .thumb_func
_thyra_hardfault:
    mov     r4, lr
    ldr     r0, =_THYRA_FAULT_HANDLER_STACK + 1024
    msr     msp, r0
    bl      _thyra_hardfault_rust
    msr     msp, r0
    bx      r4
    .thumb_func
_thyra_busfault:
    mov     r4, lr
    ldr     r0, =_THYRA_FAULT_HANDLER_STACK + 1024
    msr     msp, r0
    bl      _thyra_busfault_rust
    msr     msp, r0
    bx      r4
    .thumb_func
_thyra_usagefault:
    mov     r4, lr
    ldr     r0, =_THYRA_FAULT_HANDLER_STACK + 1024
    msr     msp, r0
    bl      _thyra_usagefault_rust
    msr     msp, r0
    bx      r4
"#
);

extern "C" {
    fn _thyra_memmanage();
    fn _thyra_hardfault();
    fn _thyra_busfault();
    fn _thyra_usagefault();
}

/// Stack the fault handlers execute on (MSP is retargeted here before any
/// handler code pushes; the faulting thread's SP may be unusable).
#[repr(align(8))]
struct HandlerStack(#[allow(dead_code)] [u8; 1024]);
#[no_mangle]
static mut _THYRA_FAULT_HANDLER_STACK: HandlerStack = HandlerStack([0; 1024]);

static MM_NESTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Dedicated stack for a faulted thread's exit path (distinct from the
/// handler stack: the exit frame is fabricated at this one's top while
/// the handler still runs on its own). Reusable: each faulted thread
/// switches away exactly once and is never resumed.
#[repr(align(8))]
struct FaultStack(#[allow(dead_code)] [u8; 1024]);
static mut FAULT_STACK: FaultStack = FaultStack([0; 1024]);

const SCB_HFSR: usize = 0xE000_ED2C;
const SCB_BFAR: usize = 0xE000_ED38;

#[no_mangle]
unsafe extern "C" fn _thyra_memmanage_rust() -> u32 {
    fault_common("MEMMANAGE FAULT")
}

#[no_mangle]
unsafe extern "C" fn _thyra_busfault_rust() -> u32 {
    fault_common("BUS FAULT")
}

#[no_mangle]
unsafe extern "C" fn _thyra_usagefault_rust() -> u32 {
    fault_common("USAGE FAULT")
}

#[no_mangle]
unsafe extern "C" fn _thyra_hardfault_rust() -> u32 {
    let hfsr = read_volatile(SCB_HFSR as *const u32);
    write_volatile(SCB_HFSR as *mut u32, hfsr); // W1C
    fault_common(if hfsr & (1 << 30) != 0 {
        "HARD FAULT (escalated)"
    } else {
        "HARD FAULT"
    })
}

/// Policy: any fault in a task kills that task (report, then resume into
/// the kernel exit path on a clean stack). Faults in the idle thread, or
/// faults during fault handling, park the core with a report.
unsafe fn fault_common(kind: &str) -> u32 {
    let cfsr = read_volatile(SCB_CFSR as *const u32);
    let mmfar = read_volatile(SCB_MMFAR as *const u32);
    let bfar = read_volatile(SCB_BFAR as *const u32);

    if MM_NESTED.swap(true, core::sync::atomic::Ordering::AcqRel)
        || thyra_kernel::sched::current_is_idle()
    {
        kprintln!("\n{kind} (unrecoverable): cfsr {cfsr:#010x}, mmfar {mmfar:#010x}, bfar {bfar:#010x}");
        crate::park();
    }

    kprintln!(
        "\n{kind} in thread '{}': cfsr {cfsr:#010x}, mmfar {mmfar:#010x}: terminating thread",
        thyra_kernel::sched::current_name()
    );
    write_volatile(SCB_CFSR as *mut u32, cfsr); // W1C

    extern "C" {
        fn _thyra_task_exit() -> !;
    }
    let top = core::ptr::addr_of_mut!(FAULT_STACK) as usize + 1024;
    let frame = (top - 32) as *mut u32;
    for i in 0..6 {
        frame.add(i).write(0); // r0-r3, r12, lr
    }
    frame.add(6).write(_thyra_task_exit as *const () as u32 & !1); // PC
    frame.add(7).write(0x0100_0000); // xPSR (Thumb)

    MM_NESTED.store(false, core::sync::atomic::Ordering::Release);
    frame as u32
}

// ---- D-cache maintenance (for DMA coherency) -------------------------------

const SCB_DCCMVAC: usize = 0xE000_EF68; // clean by address
const SCB_DCIMVAC: usize = 0xE000_EF5C; // invalidate by address
const CACHE_LINE: usize = 32;

/// Write back any dirty cache lines covering [addr, addr+len) to memory
/// (call BEFORE a DMA device reads the buffer).
pub fn dcache_clean(addr: usize, len: usize) {
    unsafe {
        asm!("dsb");
        let mut a = addr & !(CACHE_LINE - 1);
        while a < addr + len {
            write_volatile(SCB_DCCMVAC as *mut u32, a as u32);
            a += CACHE_LINE;
        }
        asm!("dsb", "isb");
    }
}

/// Drop any cached lines covering [addr, addr+len) (call AFTER a DMA
/// device wrote the buffer, before the CPU reads it).
pub fn dcache_invalidate(addr: usize, len: usize) {
    unsafe {
        asm!("dsb");
        let mut a = addr & !(CACHE_LINE - 1);
        while a < addr + len {
            write_volatile(SCB_DCIMVAC as *mut u32, a as u32);
            a += CACHE_LINE;
        }
        asm!("dsb", "isb");
    }
}
