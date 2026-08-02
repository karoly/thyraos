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

    // Entered at EL2, stay there; entered at EL1, carry on. The level
    // decides the arch timer: at EL2 CNTP_* is the EL2 physical timer
    // (PPI 26), below it the non-secure EL1 one (PPI 30).
    //
    // E2H redirects the *_EL1 registers this kernel writes — SCTLR, VBAR,
    // TTBR0, TCR, MAIR, CPACR, CNTP_* — to their EL2 equivalents, so the
    // code below is unchanged either way.
2:  mrs     x1, CurrentEL
    and     x1, x1, #0xc
    cmp     x1, #8                  // 0b10 << 2 == EL2
    b.ne    5f

    mrs     x1, hcr_el2
    orr     x1, x1, #(1 << 31)      // RW
    orr     x1, x1, #(1 << 34)      // E2H: VHE register redirection
    orr     x1, x1, #(1 << 27)      // TGE: host runs at EL2
    msr     hcr_el2, x1
    isb

    // Zero offset: virtual and physical counters agree.
    msr     cntvoff_el2, xzr

    // ICC_SRE_EL2: SRE enables the GICv3 system-register interface,
    // Enable permits EL1 to access ICC_SRE_EL1.
    mrs     x1, s3_4_c12_c9_5       // ICC_SRE_EL2
    orr     x1, x1, #1              // SRE
    orr     x1, x1, #(1 << 3)       // Enable
    msr     s3_4_c12_c9_5, x1
    isb

    // The aarch64-unknown-none target is hard-float, so rustc freely emits
    // SIMD; CPACR_EL1 resets with FP/SIMD trapped at EL1. Untrap before
    // any Rust code runs.
5:  mov     x1, #(3 << 20)          // CPACR_EL1.FPEN = 0b11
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
