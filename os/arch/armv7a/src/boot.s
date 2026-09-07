// Entry from U-Boot's `go`: the CPU is in SVC mode.
//
// We enter under U-Boot's MMU rather than switching it off, and hand it
// over to `mmu::take_over` from `kmain` instead. Its `dcache off` clears
// SCTLR.M as well as SCTLR.C, and with the MMU off ARMv7-A treats all
// memory as Strongly-Ordered, where LDREX/STREX is UNPREDICTABLE: which
// is what every Rust atomic RMW in the kernel (Task::spawn's
// `taken.swap`, the tick counter, the scheduler) compiles to. They would
// spin forever. So the chainload sequence is `dcache flush; icache off`:
// flush our freshly-loaded bytes out to DRAM, drop any stale instruction
// lines, and leave the MMU mapping DRAM as Normal memory. The switch to
// our own tables is then one identity map replacing another, with the
// MMU never off in between.
//
// `go` calls us as `entry(argc, argv)`, NOT with the ATAG/machine/DTB
// triple a Linux kernel gets, so there is no device tree to inherit; we
// pass 0 rather than a junk pointer.
    .section .text.boot, "ax"
    .global _start
_start:
    // Mask IRQ/FIQ and force SVC mode, whatever U-Boot left us in.
    cpsid   if
    mrs     r3, cpsr
    bic     r3, r3, #0x1f
    orr     r3, r3, #0x13          // SVC
    msr     cpsr_c, r3

    // Secondary cores park: whoever the bootloader entered is core 0
    // and the rest are started later, by us.
    mrc     p15, 0, r3, c0, c0, 5  // MPIDR
    and     r3, r3, #0xff
    cmp     r3, #0
    bne     park

    // Name this core before a single Rust instruction runs. TPIDRPRW is
    // UNKNOWN out of reset and `core_id()` reads it in every critical
    // section, so one read ahead of the stamp would index the
    // scheduler's per-core arrays with whatever was left there.
    mov     r3, #0
    mcr     p15, 0, r3, c13, c0, 4 // TPIDRPRW

    // Every mode that can take an exception needs its own stack, or its
    // handler corrupts whatever SP_<mode> happened to contain at reset.
    msr     cpsr_c, #0xd2          // IRQ mode, interrupts masked
    ldr     sp, =__irq_stack_top
    msr     cpsr_c, #0xd7          // Abort mode
    ldr     sp, =__abt_stack_top
    msr     cpsr_c, #0xdb          // Undefined mode
    ldr     sp, =__und_stack_top
    msr     cpsr_c, #0xd1          // FIQ mode
    ldr     sp, =__fiq_stack_top
    msr     cpsr_c, #0xd3          // back to SVC
    ldr     sp, =__stack_top

    // Zero .bss.
    ldr     r3, =__bss_start
    ldr     r4, =__bss_end
    mov     r5, #0
1:  cmp     r3, r4
    bhs     2f
    str     r5, [r3], #4
    b       1b

    // kmain(dtb) — no device tree from `go`, so 0.
2:  mov     r0, #0
    bl      kmain

park:
    wfi
    b       park
