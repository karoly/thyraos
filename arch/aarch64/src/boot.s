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

    // Which EL did the previous stage leave us in? QEMU's -kernel entry
    // gives EL1, but a bootloader sitting on ATF (Realtek's chain) hands
    // off at EL2. Everything below — CPACR_EL1, VBAR_EL1, the EL1
    // physical timer — is written for EL1, so drop down rather than
    // silently running one level up with the wrong system registers.
2:  mrs     x1, CurrentEL
    and     x1, x1, #0xc
    cmp     x1, #8                  // 0b10 << 2 == EL2
    b.ne    5f

    mrs     x1, hcr_el2
    orr     x1, x1, #(1 << 31)      // RW: EL1 is AArch64
    msr     hcr_el2, x1

    // Let EL1 read the counter and use the physical timer, and leave the
    // virtual offset at zero so both agree.
    mrs     x1, cnthctl_el2
    orr     x1, x1, #3              // EL1PCTEN | EL1PCEN
    msr     cnthctl_el2, x1
    msr     cntvoff_el2, xzr

    // SCTLR_EL1 with its RES1 bits set, MMU and caches off.
    mov     x1, #0x0800
    movk    x1, #0x30d0, lsl #16
    msr     sctlr_el1, x1

    // A GICv3's CPU interface is reached through ICC_* system registers,
    // and EL1 may only touch them when ICC_SRE_EL2.Enable is set. Do it
    // here, while we still have EL2. (Only boards that hand off at EL2
    // reach this, and those are the GICv3 ones.)
    mrs     x1, s3_4_c12_c9_5       // ICC_SRE_EL2
    orr     x1, x1, #1              // SRE
    orr     x1, x1, #(1 << 3)       // Enable: EL1 access permitted
    msr     s3_4_c12_c9_5, x1
    isb

    mov     x1, #0x3c5              // EL1h, DAIF masked
    msr     spsr_el2, x1
    adr     x1, 5f
    msr     elr_el2, x1
    eret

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
