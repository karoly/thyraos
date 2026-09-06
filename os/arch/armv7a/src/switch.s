// Cooperative context switch and thread trampoline (SVC mode).
//
// Frame (36 bytes): r4-r11, lr — the AAPCS callee-saved set. VFP state is
// not saved: the armv7a-none-eabi target is soft-float, like every other
// ThyraOS target.
    .section .text
    .global _thyra_switch
// r0 = &mut prev_sp (written), r1 = next_sp. Call with IRQs masked.
_thyra_switch:
    push    {{r4-r11, lr}}
    str     sp, [r0]
    mov     sp, r1
    pop     {{r4-r11, lr}}
    bx      lr

// First run of a fresh thread: init_stack parks the entry fn in r4 and
// its argument in r5, and points lr here. Returning exits the task.
// IRQs stay masked: the kernel trampoline unmasks after it releases
// the critical section the fresh thread inherits.
    .global _thyra_thread_tramp
_thyra_thread_tramp:
    mov     r0, r5
    blx     r4
    bl      _thyra_task_exit
