// Boot entry. Previous stage enters with MMU off, dtb pointer in x0.
    .section .text.boot, "ax"
    .global _start
_start:
    // Only the boot core proceeds; park the rest (PSCI brings them up later).
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbz     x1, 2f
1:  wfe
    b       1b

    // The aarch64-unknown-none target is hard-float, so rustc freely emits
    // SIMD; CPACR_EL1 resets with FP/SIMD trapped at EL1. Untrap before
    // any Rust code runs.
2:  mov     x1, #(3 << 20)          // CPACR_EL1.FPEN = 0b11
    msr     cpacr_el1, x1
    isb

    ldr     x1, =__stack_top
    mov     sp, x1

    // Zero .bss. x0 (dtb pointer) stays untouched all the way into kmain.
    ldr     x1, =__bss_start
    ldr     x2, =__bss_end
3:  cmp     x1, x2
    b.hs    4f
    str     xzr, [x1], #8
    b       3b

4:  bl      kmain
    b       1b
