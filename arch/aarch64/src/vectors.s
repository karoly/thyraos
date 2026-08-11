// EL1 exception vector table: 16 entries, 0x80 bytes apart, 2 KiB aligned.
// Only "current EL, SPx" sync + IRQ get real handling for now; everything
// else funnels into the fatal reporter with its vector index.

.macro ventry label
.balign 0x80
    b       \label
.endm

.macro unhandled idx
_unh_\idx:
    mov     x0, #\idx
    mrs     x1, esr_el1
    mrs     x2, elr_el1
    mrs     x3, far_el1
    b       aarch64_unhandled_exception
.endm

    .section .text
.balign 0x800
.global _vector_table
_vector_table:
    ventry  _unh_0              // current EL, SP0: sync
    ventry  _unh_1              // current EL, SP0: IRQ
    ventry  _unh_2              // current EL, SP0: FIQ
    ventry  _unh_3              // current EL, SP0: SError
    ventry  _sync_spx           // current EL, SPx: sync (fault recovery)
    ventry  _irq_spx            // current EL, SPx: IRQ
    ventry  _fiq_spx            // current EL, SPx: FIQ (GIC Group 0)
    ventry  _unh_7              // current EL, SPx: SError
    ventry  _unh_8              // lower EL, aarch64: sync
    ventry  _unh_9              // lower EL, aarch64: IRQ
    ventry  _unh_10             // lower EL, aarch64: FIQ
    ventry  _unh_11             // lower EL, aarch64: SError
    ventry  _unh_12             // lower EL, aarch32: sync
    ventry  _unh_13             // lower EL, aarch32: IRQ
    ventry  _unh_14             // lower EL, aarch32: FIQ
    ventry  _unh_15             // lower EL, aarch32: SError

// Synchronous faults (a stack overflow hitting its MMU guard page, a
// bad access, an undefined instruction). AArch64 exception ENTRY uses
// no stack at all (ELR/SPSR go to system registers), so the handler is
// free to move SP to a dedicated fault stack BEFORE saving anything:
// that is what lets a thread which just overflowed its stack be
// reported and killed instead of faulting again inside the handler.
// The Rust side does not return for a thread fault; it schedules away.
_sync_spx:
    // Per-core fault stack: TPIDR_EL1 holds this core's id (see the
    // core_id hook), so index the tops array by it. A shared word
    // would collide when two cores fault at once.
    mrs     x1, tpidr_el1
    ldr     x0, =_THYRA_FAULT_STACK_TOPS
    ldr     x0, [x0, x1, lsl #3]
    mov     sp, x0
    mov     x0, #4
    mrs     x1, esr_el1
    mrs     x2, elr_el1
    mrs     x3, far_el1
    b       aarch64_sync_fault

// Full-context interrupt path. An IRQ arrives asynchronously, so it
// can land anywhere, including inside a vectorized memcpy with live q
// registers; the Rust handler (and any thread maybe_preempt switches
// to) then clobbers the caller-saved FP/SIMD set. So this frame saves
// the FULL q0-q31 + FPCR/FPSR, not just the cooperative callee-saved
// d8-d15 that switch.s handles: without it, an interrupt mid-SIMD is
// silent data corruption. Frame is 800 bytes: x0-x30 + ELR/SPSR +
// FPCR/FPSR at the base (0..280), q0-q31 above (288..800).
// Instantiated twice: IRQ carries Group 1, FIQ carries Group 0.
.macro exc_path name, handler
\name:
    sub     sp, sp, #800
    stp     x0, x1, [sp, #0]
    stp     x2, x3, [sp, #16]
    stp     x4, x5, [sp, #32]
    stp     x6, x7, [sp, #48]
    stp     x8, x9, [sp, #64]
    stp     x10, x11, [sp, #80]
    stp     x12, x13, [sp, #96]
    stp     x14, x15, [sp, #112]
    stp     x16, x17, [sp, #128]
    stp     x18, x19, [sp, #144]
    stp     x20, x21, [sp, #160]
    stp     x22, x23, [sp, #176]
    stp     x24, x25, [sp, #192]
    stp     x26, x27, [sp, #208]
    stp     x28, x29, [sp, #224]
    str     x30, [sp, #240]
    mrs     x9, elr_el1
    mrs     x10, spsr_el1
    stp     x9, x10, [sp, #248]
    mrs     x9, fpcr
    mrs     x10, fpsr
    stp     x9, x10, [sp, #264]
    stp     q0, q1, [sp, #288]
    stp     q2, q3, [sp, #320]
    stp     q4, q5, [sp, #352]
    stp     q6, q7, [sp, #384]
    stp     q8, q9, [sp, #416]
    stp     q10, q11, [sp, #448]
    stp     q12, q13, [sp, #480]
    stp     q14, q15, [sp, #512]
    stp     q16, q17, [sp, #544]
    stp     q18, q19, [sp, #576]
    stp     q20, q21, [sp, #608]
    stp     q22, q23, [sp, #640]
    stp     q24, q25, [sp, #672]
    stp     q26, q27, [sp, #704]
    stp     q28, q29, [sp, #736]
    stp     q30, q31, [sp, #768]

    bl      \handler

    ldp     q0, q1, [sp, #288]
    ldp     q2, q3, [sp, #320]
    ldp     q4, q5, [sp, #352]
    ldp     q6, q7, [sp, #384]
    ldp     q8, q9, [sp, #416]
    ldp     q10, q11, [sp, #448]
    ldp     q12, q13, [sp, #480]
    ldp     q14, q15, [sp, #512]
    ldp     q16, q17, [sp, #544]
    ldp     q18, q19, [sp, #576]
    ldp     q20, q21, [sp, #608]
    ldp     q22, q23, [sp, #640]
    ldp     q24, q25, [sp, #672]
    ldp     q26, q27, [sp, #704]
    ldp     q28, q29, [sp, #736]
    ldp     q30, q31, [sp, #768]
    ldp     x9, x10, [sp, #264]
    msr     fpcr, x9
    msr     fpsr, x10
    ldp     x9, x10, [sp, #248]
    msr     elr_el1, x9
    msr     spsr_el1, x10
    ldp     x0, x1, [sp, #0]
    ldp     x2, x3, [sp, #16]
    ldp     x4, x5, [sp, #32]
    ldp     x6, x7, [sp, #48]
    ldp     x8, x9, [sp, #64]
    ldp     x10, x11, [sp, #80]
    ldp     x12, x13, [sp, #96]
    ldp     x14, x15, [sp, #112]
    ldp     x16, x17, [sp, #128]
    ldp     x18, x19, [sp, #144]
    ldp     x20, x21, [sp, #160]
    ldp     x22, x23, [sp, #176]
    ldp     x24, x25, [sp, #192]
    ldp     x26, x27, [sp, #208]
    ldp     x28, x29, [sp, #224]
    ldr     x30, [sp, #240]
    add     sp, sp, #800
    eret
.endm

    exc_path _irq_spx, aarch64_irq_handler
    exc_path _fiq_spx, aarch64_fiq_handler

    unhandled 0
    unhandled 1
    unhandled 2
    unhandled 3
    unhandled 4
    unhandled 7
    unhandled 8
    unhandled 9
    unhandled 10
    unhandled 11
    unhandled 12
    unhandled 13
    unhandled 14
    unhandled 15
