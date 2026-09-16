//! The real ARMv7E-M implementation (compiled only for thumbv7em targets).
//!
//! Cortex-M needs no boot assembly at all: hardware loads SP from vector
//! slot 0 and jumps to slot 1, and exception handlers use the plain C ABI
//! (the core stacks r0-r3/r12/lr/pc/xPSR itself). `reset` is ordinary Rust
//! that initializes .data/.bss and calls the platform's `kmain`.

use core::arch::{asm, global_asm};
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use thyra_kernel::{kprintln, timer};

pub use crate::ProbeFault;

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
    bl      _thyra_armv7em_arm_guard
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
    let sp: u32;
    unsafe { asm!("mov {}, sp", out(reg) sp, options(nomem, nostack)) };
    // Slot 0 (the boot/idle context) has no tracked stack: leave the
    // limit disabled rather than guessing. And never arm a limit above
    // the live stack pointer: a thread that has faulted is resumed on
    // the arch's exit stack, not on its own, and gets switched away and
    // back before it reaches the exit path if a tick lands during the
    // fault report. Its tracked base is then meaningless, and a limit
    // set from it sat above sp, so the very next push (PendSV's own
    // entry stacking) overflowed, escalated to HardFault inside a
    // handler, and locked the core. Seen on the LPC55S69 at suite test
    // 018 every time; the DISCO's MPU guard never had this failure mode
    // because a region at the old base simply does not cover the exit
    // stack.
    let limit = if base == 0 { 0 } else { (base + 32) as u32 & !7 };
    let limit = if limit > sp { 0 } else { limit };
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
    /// A slot the architecture reserves. Zero, not a handler: some
    /// boot ROMs read these words as data (see the table below).
    #[allow(dead_code)]
    reserved: u32,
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
    // Exceptions 8, 9, 10 and 13 are reserved on every Cortex-M, and
    // the core never fetches them, so what sits there is data. NXP's
    // LPC55 boot ROM reads exactly these words as the image header
    // (length at 0x20, image type at 0x24, header offset at 0x28, load
    // address at 0x34) and boots a plain image only if the type is
    // zero; a handler address there names a type that does not exist,
    // and the ROM refuses the image without a word. Every vendor
    // startup file puts zeros here for that reason. Slot 7 stays a
    // handler: it is SecureFault on v8-M.
    v[6] = Vector { reserved: 0 }; // 8
    v[7] = Vector { reserved: 0 }; // 9
    v[8] = Vector { reserved: 0 }; // 10
    v[11] = Vector { reserved: 0 }; // 13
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

static IRQ_HANDLERS: thyra_kernel::irq::HandlerTable<NUM_IRQS> =
    thyra_kernel::irq::HandlerTable::new("NVIC IRQ");

/// Install a handler for NVIC interrupt `irq` (also unmasks it).
pub fn irq_register(irq: usize, handler: fn()) {
    if IRQ_HANDLERS.set(irq, handler) {
        irq_enable(irq);
    }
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

fn irq_disable(irq: usize) {
    unsafe {
        write_volatile(
            (NVIC_ICER + 4 * (irq / 32)) as *mut u32,
            1 << (irq % 32),
        );
    }
}

/// Every NVIC line lands here; the kernel's bracket runs the owner (or
/// masks an orphan) and pends PendSV for any wake it caused.
unsafe extern "C" fn irq_dispatch() {
    let irq = active_exception() - 16;
    thyra_kernel::irq::handler(|| {
        IRQ_HANDLERS.dispatch(irq, irq_disable);
    });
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

    // Word stores, byte stores only for an unaligned tail. A byte
    // store into ECC RAM is a read-modify-write inside the memory
    // controller, and the MCXN947's ECC block was seen losing such
    // stores while its clock gating is still on, which nothing has
    // switched off at this point; word stores are also four times
    // fewer bus cycles. Every linker script aligns both sections to
    // 4, so the tails are empty in practice.
    let mut b = addr_of_mut!(__bss_start);
    let bss_end = addr_of_mut!(__bss_end);
    while (b as usize) + 4 <= bss_end as usize {
        write_volatile(b as *mut u32, 0);
        b = b.add(4);
    }
    while b < bss_end {
        write_volatile(b, 0);
        b = b.add(1);
    }

    let mut d = addr_of_mut!(__data_start);
    let data_end = addr_of_mut!(__data_end);
    let mut l = addr_of!(__data_load);
    while (d as usize) + 4 <= data_end as usize {
        write_volatile(d as *mut u32, read_volatile(l as *const u32));
        d = d.add(4);
        l = l.add(4);
    }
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

/// Nothing to unmask at thread start: the deferred-switch model only
/// runs PendSV once the blocking section has restored PRIMASK, so a
/// fresh thread already begins with interrupts open.
pub fn irq_unmask() {}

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

/// SysTick reloads itself, so the tick source has nothing to re-arm.
fn no_rearm() {}

static TICK: thyra_kernel::irq::TickSource = thyra_kernel::irq::TickSource { rearm: no_rearm };

unsafe extern "C" fn systick() {
    // A reschedule request pends PendSV, which tail-chains after us.
    thyra_kernel::irq::handler(|| thyra_kernel::irq::tick(&TICK));
}

const MPU_RNR: usize = 0xE000_ED98;
const MPU_RBAR: usize = 0xE000_ED9C;
const MPU_RASR: usize = 0xE000_EDA0; // v7-M region attr/size (v8-M: RLAR, same address)
const MPU_CTRL: usize = 0xE000_ED94;
const SCB_SHCSR: usize = 0xE000_ED24;
const SCB_MMFAR: usize = 0xE000_ED34;


/// One MPU region, rearmed at every context switch over the *running*
/// thread's stack base: only the running thread can overflow its own
/// stack, so a single region guards every thread, however many exist.
/// (The old scheme burned one region per TCB slot: the M4 has 8, so
/// slot 8 onward, netd and friends, ran bare, and an overflow there
/// was a raw hard fault instead of a caught MemManage: found the hard
/// way when a 4 KiB buffer landed on the shell's 8 KiB stack.)
/// Region 7 exists on every v7-M MPU (8 regions on the M4, 16 on the
/// M7) and outranks the platform's region 0 (the M7's uncached IPC
/// SRAM window) if they ever overlap: a guard should win.
#[cfg(not(feature = "v8m"))]
const GUARD_REGION: u32 = 7;

/// Called by PendSV right after the stack switch (the v7-M twin of
/// `_thyra_armv8m_arm_msplim`): guard the incoming thread's stack
/// base, or disarm for untracked contexts (boot/idle, slot 0).
#[cfg(not(feature = "v8m"))]
#[no_mangle]
extern "C" fn _thyra_armv7em_arm_guard() {
    let base = thyra_kernel::sched::current_stack_base();
    unsafe {
        write_volatile(MPU_RNR as *mut u32, GUARD_REGION);
        if base == 0 {
            write_volatile(MPU_RASR as *mut u32, 0);
        } else {
            write_volatile(MPU_RBAR as *mut u32, base as u32 & !255);
            // ENABLE | SIZE=7 (2^8 = 256 B) | AP=000 (no access, even
            // privileged) | XN: any touch inside the guard traps, and
            // the guard is wider than any plausible single stack frame
            // so an overflow can't stride across it into the neighbor
            // below.
            write_volatile(MPU_RASR as *mut u32, 1 | (7 << 1) | (1 << 28));
            // MPU on with the default background map (idempotent).
            write_volatile(MPU_CTRL as *mut u32, 1 | (1 << 2));
            // Guard hits report as MemManage, not HardFault.
            write_volatile(
                SCB_SHCSR as *mut u32,
                read_volatile(SCB_SHCSR as *const u32) | (1 << 16),
            );
        }
        asm!("dsb", "isb");
    }
}

/// Stack guarding needs nothing at spawn time on either flavor: the
/// guard follows the running thread (v7-M: the rolling MPU region in
/// `_thyra_armv7em_arm_guard`; v8-M: MSPLIM), armed on every context
/// switch. Both cover EVERY thread; the per-slot MPU scheme this
/// replaces ran out of regions at slot 8.
pub fn protect_stack(_slot: usize, _base: *mut u8, _len: usize) -> usize {
    // The rolling guard is armed per context switch, not per slot, and
    // covers only the RUNNING thread's base: the generic STACK_GUARD
    // skip already keeps scans out of it.
    0
}

/// Nothing to disarm per slot: the rolling guard never outlives the
/// context switch that armed it.
pub fn unprotect_stack(_slot: usize) {}

/// No stale guards to sweep: the rolling region only ever covers the
/// RUNNING thread's stack and is rewritten at the next switch, so
/// memory changing owners (the app pool, the loader's zeroing) can
/// never sit under a guard armed for a thread that no longer exists.
pub fn unprotect_range(_addr: usize, _len: usize) {}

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
// The MSP as it stood at entry rides in r3 and reaches Rust as the
// third argument: that is where the hardware frame lies, and a probed
// access that faulted (see `probe_read32`) resumes from that frame
// with only its PC rewritten, so the thread lives on. The MemManage
// shim also copies r4 to r11 out to `_THYRA_FAULT_HI_REGS` before it
// touches anything and reloads them on the way back: the MMIO trace
// (`mmio_trace`) emulates a faulting store from the full register
// set and may write a base register back.
// ARMv8-M adds one step before MSP moves: drop the stack limit. The
// limit is still the dead thread's, and the handler stack is wherever
// the linker put it, which on the LPC55S69 is BELOW every thread stack
// in the suite image. With the limit armed, the handler's first push
// faulted again (STKOF), UsageFault escalated to HardFault, HardFault
// hit the same limit, and the core locked up silently at test 018. The
// Thingy:53 never showed it because its link order left the handler
// stack above the threads. The dying thread never resumes, and PendSV
// arms the next thread's limit afresh, so clearing it here loses
// nothing.
#[cfg(feature = "v8m")]
macro_rules! fault_disarm_limit {
    () => {
        "    mrs     r1, msplim\n    mov     r0, #0\n    msr     msplim, r0\n"
    };
}
#[cfg(not(feature = "v8m"))]
macro_rules! fault_disarm_limit {
    () => {
        "    mov     r1, #0\n"
    };
}

global_asm!(concat!(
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
    ldr     r0, =_THYRA_FAULT_HI_REGS
    stm     r0, {{r4-r11}}
    mov     r4, lr
    mrs     r3, msp
"#,
    fault_disarm_limit!(),
    r#"    ldr     r0, =_THYRA_FAULT_HANDLER_STACK + 2048
    msr     msp, r0
    mov     r0, r4
    mov     r2, r3
    bl      _thyra_memmanage_rust
    msr     msp, r0
    mov     r2, r4
    ldr     r1, =_THYRA_FAULT_HI_REGS
    ldm     r1, {{r4-r11}}
    bx      r2
    .thumb_func
_thyra_hardfault:
    mov     r4, lr
    mrs     r3, msp
"#,
    fault_disarm_limit!(),
    r#"    ldr     r0, =_THYRA_FAULT_HANDLER_STACK + 2048
    msr     msp, r0
    mov     r0, r4
    mov     r2, r3
    bl      _thyra_hardfault_rust
    msr     msp, r0
    bx      r4
    .thumb_func
_thyra_busfault:
    mov     r4, lr
    mrs     r3, msp
"#,
    fault_disarm_limit!(),
    r#"    ldr     r0, =_THYRA_FAULT_HANDLER_STACK + 2048
    msr     msp, r0
    mov     r0, r4
    mov     r2, r3
    bl      _thyra_busfault_rust
    msr     msp, r0
    bx      r4
    .thumb_func
_thyra_usagefault:
    mov     r4, lr
    mrs     r3, msp
"#,
    fault_disarm_limit!(),
    r#"    ldr     r0, =_THYRA_FAULT_HANDLER_STACK + 2048
    msr     msp, r0
    mov     r0, r4
    mov     r2, r3
    bl      _thyra_usagefault_rust
    msr     msp, r0
    bx      r4
"#
));

extern "C" {
    fn _thyra_memmanage();
    fn _thyra_hardfault();
    fn _thyra_busfault();
    fn _thyra_usagefault();
}

/// Stack the fault handlers execute on (MSP is retargeted here before any
/// handler code pushes; the faulting thread's SP may be unusable).
///
/// Sized for the report `fault_common` prints: `kprintln!` through
/// `core::fmt` is several frames deep (about 1.1 KiB high-water was
/// measured on the STM32L053), so 1 KiB was marginal. It has to be,
/// because an underflow here does not fault; it writes straight into
/// whatever the linker placed just below, and `PROBE_RESUME` landed
/// there once, so a corrupted latch made the next real fault mistake
/// itself for a probe. The four shims load `+ HANDLER_STACK_LEN`; the
/// assert keeps that literal and this array in step.
const HANDLER_STACK_LEN: usize = 2048;
#[repr(align(8))]
struct HandlerStack(#[allow(dead_code)] [u8; HANDLER_STACK_LEN]);
#[no_mangle]
static mut _THYRA_FAULT_HANDLER_STACK: HandlerStack = HandlerStack([0; HANDLER_STACK_LEN]);
const _: () = assert!(HANDLER_STACK_LEN == 2048, "the four fault shims load + 2048; keep them in step");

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
unsafe extern "C" fn _thyra_memmanage_rust(exc_return: u32, limit_at_entry: u32, msp_at_entry: u32) -> u32 {
    fault_common(limit_at_entry, "MEMMANAGE FAULT", exc_return, msp_at_entry)
}

#[no_mangle]
unsafe extern "C" fn _thyra_busfault_rust(exc_return: u32, limit_at_entry: u32, msp_at_entry: u32) -> u32 {
    fault_common(limit_at_entry, "BUS FAULT", exc_return, msp_at_entry)
}

#[no_mangle]
unsafe extern "C" fn _thyra_usagefault_rust(exc_return: u32, limit_at_entry: u32, msp_at_entry: u32) -> u32 {
    fault_common(limit_at_entry, "USAGE FAULT", exc_return, msp_at_entry)
}

#[no_mangle]
unsafe extern "C" fn _thyra_hardfault_rust(exc_return: u32, limit_at_entry: u32, msp_at_entry: u32) -> u32 {
    let hfsr = read_volatile(SCB_HFSR as *const u32);
    write_volatile(SCB_HFSR as *mut u32, hfsr); // W1C
    fault_common(
        limit_at_entry,
        if hfsr & (1 << 30) != 0 {
            "HARD FAULT (escalated)"
        } else {
            "HARD FAULT"
        },
        exc_return,
        msp_at_entry,
    )
}

/// Policy: any fault in a task kills that task (report, then resume into
/// the kernel exit path on a clean stack). Faults in the idle thread,
/// faults during fault handling, and faults that hit while ALREADY in
/// handler mode (an ISR) park the core with a report: fabricating a
/// thread-exit frame for a fault that did not interrupt a thread would
/// "return" into the exit path with the original exception still
/// active, which can never make progress (review C3/C4 for M-class).
/// EXC_RETURN bit 3 is 1 when the fault interrupted thread mode.
/// The last fault, for a debugger. Recoverable: magic 0xFA170001, CFSR,
/// MMFAR, the stacked PC and LR, EXC_RETURN, the thread's name in two
/// words. Unrecoverable (the core parks): magic 0xFA170002, CFSR,
/// MMFAR, BFAR, EXC_RETURN, the MSP at entry. Zero until a fault.
#[export_name = "_thyra_last_fault"]
static mut LAST_FAULT: [u32; 8] = [0; 8];

unsafe fn fault_common(limit_at_entry: u32, kind: &str, exc_return: u32, msp_at_entry: u32) -> u32 {
    let cfsr = read_volatile(SCB_CFSR as *const u32);
    let mmfar = read_volatile(SCB_MMFAR as *const u32);
    let bfar = read_volatile(SCB_BFAR as *const u32);

    // An MMIO trace, when one is armed, claims every data-access fault
    // into its window, from thread or handler mode alike: it performs
    // the store itself and steps the PC, and the faulting code goes on.
    if crate::mmio_trace::on_fault(cfsr, mmfar, msp_at_entry as *mut u32) {
        return msp_at_entry;
    }

    let from_handler = exc_return & 0x8 == 0;
    if from_handler {
        // Which handler, and what the stack machinery looked like, so
        // the report can name the culprit rather than the symptom.
        let icsr = read_volatile(0xE000_ED04 as *const u32);
        let msp: u32;
        let limit: u32;
        asm!("mrs {}, msp", out(reg) msp, options(nomem, nostack));
        #[cfg(feature = "v8m")]
        asm!("mrs {}, msplim", out(reg) limit, options(nomem, nostack));
        #[cfg(not(feature = "v8m"))]
        {
            limit = 0;
        }
        let shcsr = read_volatile(SCB_SHCSR as *const u32);
        let iabr0 = read_volatile(0xE000_E300 as *const u32);
        let iabr1 = read_volatile(0xE000_E304 as *const u32);
        kprintln!(
            "\n{kind} in a handler (unrecoverable): cfsr {cfsr:#010x}, mmfar {mmfar:#010x}, bfar {bfar:#010x}, exc_return {exc_return:#010x}, active vector {}, msp {msp:#010x}, msplim now {limit:#010x} at entry {limit_at_entry:#010x}, shcsr {shcsr:#010x}, iabr {iabr0:#010x} {iabr1:#010x}",
            icsr & 0x1ff
        );
        crate::park();
    }

    // A probed access that faulted is the probe's answer, not a dead
    // thread. Record what the status register said, clear it, and land
    // the thread at the probe's resume label; the hardware frame at
    // `msp_at_entry` restores every other register as it was.
    let resume = PROBE_RESUME.load(Ordering::Acquire);
    if resume != 0 {
        PROBE_CFSR.store(cfsr, Ordering::Release);
        write_volatile(SCB_CFSR as *mut u32, cfsr); // W1C
        let frame = msp_at_entry as *mut u32;
        frame.add(6).write(resume & !1); // PC; EPSR.T stays set
        return msp_at_entry;
    }

    if MM_NESTED.swap(true, core::sync::atomic::Ordering::AcqRel)
        || thyra_kernel::sched::current_is_idle()
    {
        // The record first: the console may be gone, the debugger is not.
        let rec = core::ptr::addr_of_mut!(LAST_FAULT) as *mut u32;
        rec.write_volatile(0xFA17_0002);
        rec.add(1).write_volatile(cfsr);
        rec.add(2).write_volatile(mmfar);
        rec.add(3).write_volatile(bfar);
        rec.add(4).write_volatile(exc_return);
        rec.add(5).write_volatile(msp_at_entry);
        kprintln!("\n{kind} (unrecoverable): cfsr {cfsr:#010x}, mmfar {mmfar:#010x}, bfar {bfar:#010x}");
        crate::park();
    }

    // The thread's own frame: on PSP when EXC_RETURN says so.
    let thread_frame = if exc_return & 4 != 0 {
        let psp: u32;
        core::arch::asm!("mrs {}, psp", out(reg) psp, options(nomem, nostack));
        psp as *const u32
    } else {
        msp_at_entry as *const u32
    };
    let (stacked_lr, stacked_pc) = (thread_frame.add(5).read(), thread_frame.add(6).read());
    let name = thyra_kernel::sched::current_name();
    // The crash record, for a debugger when the console is gone:
    // `_thyra_last_fault` in the map, read as words.
    let rec = core::ptr::addr_of_mut!(LAST_FAULT) as *mut u32;
    rec.write_volatile(0xFA17_0001);
    rec.add(1).write_volatile(cfsr);
    rec.add(2).write_volatile(mmfar);
    rec.add(3).write_volatile(stacked_pc);
    rec.add(4).write_volatile(stacked_lr);
    rec.add(5).write_volatile(exc_return);
    let mut packed = [0u8; 8];
    for (d, b) in packed.iter_mut().zip(name.bytes()) {
        *d = b;
    }
    rec.add(6).write_volatile(u32::from_le_bytes([packed[0], packed[1], packed[2], packed[3]]));
    rec.add(7).write_volatile(u32::from_le_bytes([packed[4], packed[5], packed[6], packed[7]]));
    kprintln!(
        "\n{kind} in thread '{name}': cfsr {cfsr:#010x}, mmfar {mmfar:#010x}, pc {stacked_pc:#010x}, lr {stacked_lr:#010x}: terminating thread"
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

// ---- Probing an address that may not answer --------------------------------

/// Where a probed access resumes if it faults: the address of the
/// label after the access, or 0 while no probe is in flight. One
/// static is enough because every Cortex-M image here is one kernel
/// per core.
static PROBE_RESUME: AtomicU32 = AtomicU32::new(0);
/// The fault status the handler saw for the last intercepted probe.
static PROBE_CFSR: AtomicU32 = AtomicU32::new(0);

/// Read a word from `addr`, and if the bus refuses, say so instead of
/// terminating the thread.
///
/// This is how a block with no published register map is mapped: word
/// by word, keeping the answers. A fault inside the window between
/// arming and disarming `PROBE_RESUME` is caught by `fault_common`,
/// which rewrites the stacked PC to the resume label. The `dsb` after
/// the access keeps an imprecise fault inside that window; whether the
/// silicon ever raises one for a read is a bet the first scan settles.
pub fn probe_read32(addr: usize) -> Result<u32, ProbeFault> {
    let val: u32;
    let ok: u32;
    unsafe {
        asm!(
            "adr {tmp}, 2f",
            "str {tmp}, [{resume}]",
            "dsb",
            "ldr {val}, [{addr}]",
            "dsb",
            "movs {ok}, #1",
            "b 3f",
            ".p2align 2",
            "2:",
            "movs {ok}, #0",
            "movs {val}, #0",
            "3:",
            "movs {tmp}, #0",
            "str {tmp}, [{resume}]",
            addr = in(reg) addr,
            resume = in(reg) PROBE_RESUME.as_ptr(),
            tmp = out(reg) _,
            val = out(reg) val,
            ok = out(reg) ok,
        );
    }
    if ok != 0 {
        Ok(val)
    } else {
        Err(ProbeFault { cfsr: PROBE_CFSR.swap(0, Ordering::AcqRel) })
    }
}

/// Write a word to `addr` the same way. A store that the bus refuses
/// may fault imprecisely; the `dsb` waits for the answer before the
/// window closes.
pub fn probe_write32(addr: usize, val: u32) -> Result<(), ProbeFault> {
    let ok: u32;
    unsafe {
        asm!(
            "adr {tmp}, 2f",
            "str {tmp}, [{resume}]",
            "dsb",
            "str {val}, [{addr}]",
            "dsb",
            "movs {ok}, #1",
            "b 3f",
            ".p2align 2",
            "2:",
            "movs {ok}, #0",
            "3:",
            "movs {tmp}, #0",
            "str {tmp}, [{resume}]",
            addr = in(reg) addr,
            val = in(reg) val,
            resume = in(reg) PROBE_RESUME.as_ptr(),
            tmp = out(reg) _,
            ok = out(reg) ok,
        );
    }
    if ok != 0 {
        Ok(())
    } else {
        Err(ProbeFault { cfsr: PROBE_CFSR.swap(0, Ordering::AcqRel) })
    }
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
