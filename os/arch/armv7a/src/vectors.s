// ARMv7-A exception vectors: eight branch instructions, installed via
// VBAR. Only IRQ is serviced; every other entry reports itself rather
// than silently looping (the same rule as the other ports).
    .section .text
    .align 5
    .global _vector_table
_vector_table:
    b       _reset_entry
    b       _undef_entry
    b       _svc_entry
    b       _pabt_entry
    b       _dabt_entry
    b       _reserved_entry
    b       _irq_entry
    b       _fiq_entry

_reset_entry:    mov r0, #0
                 b   armv7a_unhandled_exception
_undef_entry:    mov r0, #1
                 b   armv7a_unhandled_exception
_svc_entry:      mov r0, #2
                 b   armv7a_unhandled_exception
_pabt_entry:     mov r0, #3
                 b   armv7a_unhandled_exception
_dabt_entry:     mov r0, #4
                 b   armv7a_unhandled_exception
_reserved_entry: mov r0, #5
                 b   armv7a_unhandled_exception
_fiq_entry:      mov r0, #7
                 b   armv7a_unhandled_exception

// IRQ arrives in IRQ mode with its own stack and lr = return + 4.
// Switch to SVC mode to run the handler, so a context switch inside it
// operates on the thread's own stack — the same trick the aarch64 port
// uses by staying on SPx.
_irq_entry:
    sub     lr, lr, #4
    srsdb   sp!, #0x13             // save lr/spsr onto the SVC stack
    cps     #0x13                  // switch to SVC mode
    push    {{r0-r3, r12, lr}}
    and     r1, sp, #4             // align the stack to 8 for the AAPCS
    sub     sp, sp, r1
    push    {{r1, r2}}             // a pair, so the alignment just made survives
    bl      armv7a_irq_handler
    pop     {{r1, r2}}
    add     sp, sp, r1
    pop     {{r0-r3, r12, lr}}
    rfeia   sp!                    // restore pc/cpsr
