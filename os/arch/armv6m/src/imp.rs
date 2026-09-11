//! The real ARMv6-M implementation (compiled only for thumbv6m targets).
//!
//! Cortex-M needs no boot assembly: hardware loads SP from vector slot 0
//! and jumps to slot 1, and exception handlers use the plain C ABI (the
//! core stacks r0-r3/r12/lr/pc/xPSR itself). `reset` is ordinary Rust.

use core::arch::{asm, global_asm};
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

use thyra_kernel::{kprintln, timer};

// PendSV performs every context switch (deferred model), and this is
// where ARMv6-M differs from its sibling in kind rather than degree.
//
// Thumb-1's PUSH and POP reach r0-r7, LR and PC and no further, so the
// high callee-saved registers cannot be pushed directly: r8-r11 move
// through low registers first. The frame that results is laid out
// r8-r11 at the lower addresses, then r3-r7 and LR, which is why
// `init_stack` below writes ten software words before the hardware
// frame rather than the v7-M crate's ten in a different order. r3 is
// pushed only to keep the stack 8-aligned for the AAPCS call into Rust.
//
// Interrupts are masked across the swap because SysTick could otherwise
// reschedule mid-swap. They are re-enabled BEFORE the final pop rather
// than after it, because on this architecture the pop IS the exception
// return: POP with PC in the list branches to the popped EXC_RETURN.
// An interrupt taken in that one-instruction window is harmless, since
// it tail-chains and the pop completes on return.
global_asm!(
    r#"
    .syntax unified
    .section .text._thyra_pendsv, "ax"
    .global _thyra_pendsv
    .type _thyra_pendsv, %function
    .thumb_func
_thyra_pendsv:
    cpsid   i
    push    {{r3-r7, lr}}
    mov     r3, r8
    mov     r4, r9
    mov     r5, r10
    mov     r6, r11
    push    {{r3-r6}}
    mov     r0, sp
    bl      _thyra_armv6m_swap
    mov     sp, r0
    pop     {{r3-r6}}
    mov     r8, r3
    mov     r9, r4
    mov     r10, r5
    mov     r11, r6
    cpsie   i
    pop     {{r3-r7, pc}}
"#
);

extern "C" {
    fn _thyra_pendsv();
}

#[no_mangle]
extern "C" fn _thyra_armv6m_swap(cur_sp: *mut u8) -> *mut u8 {
    thyra_kernel::sched::pendsv_swap(cur_sp)
}

// ---- Vector table ----------------------------------------------------------

union Vector {
    #[allow(dead_code)] // read by hardware, not by Rust
    handler: unsafe extern "C" fn(),
    /// A slot the architecture reserves. Zero, not a handler.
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
// cannot hold, so the platform linker script assembles the table:
// LONG(__stack_top), then these two statics in order.

#[link_section = ".vector_table.reset"]
#[export_name = "_reset_vector"]
#[used]
static RESET_VECTOR: unsafe extern "C" fn() -> ! = reset;

/// Architectural exception slots 2..=15 (NMI..SysTick).
///
/// ARMv6-M defines far fewer of these than v7-M: NMI, HardFault,
/// SVCall, PendSV and SysTick, with everything else reserved. The
/// reserved slots hold zero rather than a handler, both because the
/// core never fetches them and because some boot ROMs read those words
/// as image header fields.
#[link_section = ".vector_table.exceptions"]
#[export_name = "_exception_vectors"]
#[used]
static EXCEPTIONS: [Vector; 14] = {
    let mut v = [Vector { reserved: 0 }; 14];
    v[0] = Vector { handler: unhandled }; // 2 NMI
    v[1] = Vector { handler: _thyra_hardfault }; // 3 HardFault
    v[9] = Vector { handler: unhandled }; // 11 SVCall
    v[12] = Vector { handler: _thyra_pendsv }; // 14 PendSV
    v[13] = Vector { handler: systick }; // 15 SysTick
    v
};

/// Names for every architectural exception number (index = number).
const EXC_NAMES: [&str; 16] = [
    "thread", "Reset", "NMI", "HardFault", "reserved4", "reserved5", "reserved6", "reserved7",
    "reserved8", "reserved9", "reserved10", "SVCall", "reserved12", "reserved13", "PendSV",
    "SysTick",
];

/// The exception number currently being serviced (IPSR).
fn active_exception() -> usize {
    let ipsr: u32;
    unsafe {
        asm!("mrs {}, ipsr", out(reg) ipsr, options(nomem, nostack));
    }
    (ipsr & 0x1ff) as usize
}

/// How many NVIC lines the vector table covers. Thirty-two is the
/// architectural maximum on ARMv6-M, not a number chosen for a part,
/// which is also why the NVIC registers below are single words rather
/// than arrays.
pub const NUM_IRQS: usize = 32;

/// NVIC interrupt slots (exceptions 16..). Every slot funnels into
/// [`irq_dispatch`], which reads the active number from IPSR.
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
const NVIC_ICER: usize = 0xE000_E180;

pub fn irq_enable(irq: usize) {
    if irq < NUM_IRQS {
        unsafe { write_volatile(NVIC_ISER as *mut u32, 1 << irq) }
    }
}

fn irq_disable(irq: usize) {
    if irq < NUM_IRQS {
        unsafe { write_volatile(NVIC_ICER as *mut u32, 1 << irq) }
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
/// fired; a silent `loop {}` gives no diagnostic.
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

    // Word stores, byte stores only for an unaligned tail. Every linker
    // script aligns both sections to 4, so the tails are empty in
    // practice; on this architecture that matters more than most, since
    // an unaligned word access faults rather than being fixed up.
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

// ---- Timer and faults ------------------------------------------------------

const SYST_CSR: usize = 0xE000_E010;
const SYST_RVR: usize = 0xE000_E014;
const SYST_CVR: usize = 0xE000_E018;
const CSR_ENABLE_TICKINT_CPUCLK: u32 = 0b111;

const SCB_VTOR: usize = 0xE000_ED08;

/// Put the core in a known state: point VTOR at our vector table.
///
/// **Call this first in `kmain`, before any other Rust code.** There is
/// nothing else to establish: ARMv6-M has no CCR policy bits to inherit
/// from a boot ROM (unaligned accesses always fault, and the compiler
/// knows it for this target), and no configurable fault enables, since
/// there is only one fault.
///
/// VTOR is optional in ARMv6-M and present on the Cortex-M0+ parts this
/// targets. On an M0 without it the write lands in a reserved word and
/// the table must be at zero, which it is for a board that boots from
/// its own flash.
pub fn init_cpu(vector_table: usize) {
    unsafe {
        write_volatile(SCB_VTOR as *mut u32, vector_table as u32);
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
///
/// PRIMASK is all this architecture has: there is no BASEPRI, so a
/// critical section masks every interrupt rather than those below a
/// priority. The kernel's model wants exactly that.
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
/// frame (r8-r11, r3-r7, EXC_RETURN) under a fabricated hardware
/// exception frame. The thread starts life by being "returned to" from
/// PendSV, so the layout must match what the handler above pops, which
/// is the only thing that differs from the v7-M crate: the same ten
/// words, holding different registers.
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

// ---- Stack guards: none ----------------------------------------------------

/// No MPU on the Cortex-M0+ parts this targets, so a stack overflow
/// corrupts whatever lies below instead of faulting, as on ARMv7-A and
/// riscv64. Returning zero tells the kernel that nothing was armed, so
/// diagnostics do not avoid reading memory that is perfectly readable.
pub fn protect_stack(_slot: usize, _base: *mut u8, _len: usize) -> usize {
    0
}

pub fn unprotect_stack(_slot: usize) {}

pub fn unprotect_range(_addr: usize, _len: usize) {}

// ---- Cache maintenance: none -----------------------------------------------

/// The Cortex-M0+ has no data cache, so a DMA buffer is coherent by
/// construction and there is nothing to clean.
pub fn dcache_clean(_addr: usize, _len: usize) {}

/// As [`dcache_clean`]: nothing is cached, so nothing is stale.
pub fn dcache_invalidate(_addr: usize, _len: usize) {}

// ---- The one fault ---------------------------------------------------------

// The faulting thread's r4 is clobbered here, which is sound because a
// thread that faults is never resumed: the handler returns onto a
// fabricated frame that enters the kernel's exit path instead.
global_asm!(
    r#"
    .syntax unified
    .section .text._thyra_faults, "ax"
    .global _thyra_hardfault
    .type _thyra_hardfault, %function
    .thumb_func
_thyra_hardfault:
    mov     r4, lr
    ldr     r0, =_THYRA_FAULT_HANDLER_STACK + 512
    msr     msp, r0
    mov     r0, r4
    bl      _thyra_hardfault_rust
    msr     msp, r0
    bx      r4
"#
);

extern "C" {
    fn _thyra_hardfault();
}

/// Stack the fault handler executes on (MSP is retargeted here before
/// any handler code pushes; the faulting thread's SP may be unusable).
///
/// The handler reaches its top with `ldr rd, =symbol + 512`, which the
/// assembler resolves through the literal pool: Thumb-1 has no
/// add-immediate wide enough to do it at run time.
#[repr(align(8))]
struct HandlerStack(#[allow(dead_code)] [u8; 512]);
#[no_mangle]
static mut _THYRA_FAULT_HANDLER_STACK: HandlerStack = HandlerStack([0; 512]);

/// Dedicated stack for a faulted thread's exit path, distinct from the
/// handler stack: the exit frame is fabricated at this one's top while
/// the handler still runs on its own. Reusable, since each faulted
/// thread switches away exactly once and is never resumed.
#[repr(align(8))]
struct FaultStack(#[allow(dead_code)] [u8; 512]);
static mut FAULT_STACK: FaultStack = FaultStack([0; 512]);

static NESTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Policy, as on every other architecture here: a fault in a task kills
/// that task and the system runs on. A fault in the idle thread, during
/// fault handling, or while already in handler mode parks the core with
/// a report, because returning into an exit path with the original
/// exception still active can never make progress.
///
/// What a report can say is thinner here than on v7-M. There is no
/// CFSR, MMFAR or BFAR in this architecture, so "why" is not available
/// from any register; what is available is where, from the PC in the
/// frame the core stacked, and that is what this prints.
#[no_mangle]
unsafe extern "C" fn _thyra_hardfault_rust(exc_return: u32) -> u32 {
    let from_handler = exc_return & 0x8 == 0;
    let stacked = if from_handler {
        let msp: u32;
        asm!("mrs {}, msp", out(reg) msp, options(nomem, nostack));
        msp
    } else {
        let psp: u32;
        asm!("mrs {}, psp", out(reg) psp, options(nomem, nostack));
        psp
    };
    // The hardware frame is r0-r3, r12, lr, pc, xPSR: the sixth and
    // seventh words are the return address and the faulting PC.
    let pc = read_volatile((stacked as usize + 24) as *const u32);
    let lr = read_volatile((stacked as usize + 20) as *const u32);

    if from_handler {
        let icsr = read_volatile(SCB_ICSR as *const u32);
        kprintln!(
            "\nHARD FAULT in a handler (unrecoverable): pc {pc:#010x}, lr {lr:#010x}, active vector {}",
            icsr & 0x1ff
        );
        crate::park();
    }

    if thyra_kernel::rmw::swap_bool(&NESTED, true, core::sync::atomic::Ordering::AcqRel)
        || thyra_kernel::sched::current_is_idle()
    {
        kprintln!("\nHARD FAULT (unrecoverable): pc {pc:#010x}, lr {lr:#010x}");
        crate::park();
    }

    kprintln!(
        "\nHARD FAULT in thread '{}': pc {pc:#010x}, lr {lr:#010x}: terminating thread",
        thyra_kernel::sched::current_name()
    );

    extern "C" {
        fn _thyra_task_exit() -> !;
    }
    let top = core::ptr::addr_of_mut!(FAULT_STACK) as usize + 512;
    let frame = (top - 32) as *mut u32;
    for i in 0..6 {
        frame.add(i).write(0); // r0-r3, r12, lr
    }
    frame.add(6).write(_thyra_task_exit as *const () as u32 & !1); // PC
    frame.add(7).write(0x0100_0000); // xPSR (Thumb)

    NESTED.store(false, core::sync::atomic::Ordering::Release);
    frame as u32
}
