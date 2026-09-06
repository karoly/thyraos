// Cooperative context switch and thread trampoline.
//
// Frame layout (160 bytes, matches init_stack in imp.rs):
//   0:x19 8:x20 16:x21 24:x22 32:x23 40:x24 48:x25 56:x26 64:x27 72:x28
//   80:x29 88:x30 96:d8 104:d9 112:d10 120:d11 128:d12 136:d13 144:d14 152:d15

    .section .text
.global _thyra_switch
// x0 = &mut prev_sp (written), x1 = next_sp. Call with IRQs masked.
_thyra_switch:
    sub     sp, sp, #160
    stp     x19, x20, [sp, #0]
    stp     x21, x22, [sp, #16]
    stp     x23, x24, [sp, #32]
    stp     x25, x26, [sp, #48]
    stp     x27, x28, [sp, #64]
    stp     x29, x30, [sp, #80]
    stp     d8,  d9,  [sp, #96]
    stp     d10, d11, [sp, #112]
    stp     d12, d13, [sp, #128]
    stp     d14, d15, [sp, #144]
    mov     x9, sp
    str     x9, [x0]

    mov     sp, x1
    ldp     x19, x20, [sp, #0]
    ldp     x21, x22, [sp, #16]
    ldp     x23, x24, [sp, #32]
    ldp     x25, x26, [sp, #48]
    ldp     x27, x28, [sp, #64]
    ldp     x29, x30, [sp, #80]
    ldp     d8,  d9,  [sp, #96]
    ldp     d10, d11, [sp, #112]
    ldp     d12, d13, [sp, #128]
    ldp     d14, d15, [sp, #144]
    add     sp, sp, #160
    ret

// First-run entry for a fresh thread: init_stack parks the entry fn in
// x19 and its argument in x20, and points x30 here. If the entry function
// returns, the task exits cleanly. IRQs stay MASKED here: the kernel
// trampoline unmasks them itself, after it has released the critical
// section the fresh thread inherits (unmasking first let the tick
// nest that section and switch at depth 2).
.global _thyra_thread_tramp
_thyra_thread_tramp:
    mov     x0, x20
    blr     x19
    bl      _thyra_task_exit
