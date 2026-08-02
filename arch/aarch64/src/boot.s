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
    // gives EL1; a bootloader on ATF (Realtek's chain) hands off at EL2,
    // because U-Boot's `boot_jump_linux` ends in
    // `armv8_switch_to_el2(..., ES_TO_AARCH64)`.
    //
    // Stay at EL2 in that case rather than dropping. The exception level
    // decides which arch timer the OS gets: Linux's
    // `is_kernel_in_hyp_mode()` is just `CurrentEL == EL2`, and
    // `arch_timer_select_ppi()` then picks ARCH_TIMER_HYP_PPI — the EL2
    // physical timer, `GIC_PPI 10` (INTID 26). That is the PPI firmware
    // configures for the normal world; the EL1 timers (27, 30) are left in
    // GIC Group 0 and are unreachable, which is exactly what dropping to
    // EL1 cost us on the RTD1619B.
    //
    // VHE makes this free: with HCR_EL2.E2H set, every *_EL1 register this
    // kernel writes — SCTLR, VBAR, TTBR0, TCR, MAIR, CPACR, and CNTP_* —
    // redirects to its EL2 equivalent. The kernel stays written for EL1.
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

    // Counter offset zero so virtual and physical agree.
    msr     cntvoff_el2, xzr

    // GICv3's CPU interface is reached through ICC_* system registers;
    // ICC_SRE_EL2.SRE must be set before they are usable.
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
