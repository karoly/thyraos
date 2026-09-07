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

// Where a core released by the platform lands. Everything here happens
// before any Rust runs, and the order is not negotiable.
//
// The core arrives with its MMU and caches off, interrupts unmasked, in
// whatever mode the reset controller chose, and with no stack. A fault
// in that state branches through address zero and executes whatever is
// there, which on this board reset the machine rather than reporting
// anything, so the vectors are installed before anything can fault.
//
// The five stacks are not optional either: ARMv7-A banks SP per mode,
// and a secondary that shared the primary's SP_irq would corrupt it on
// its first timer interrupt. The sizes and their order match what the
// linker script gives the primary.
    .set SEC_BLOCK, 0x8000         // per-core, and _THYRA_SECONDARY_STACKS agrees
    .set SEC_SVC,   0x4000
    .set SEC_IRQ,   0x2000
    .set SEC_ABT,   0x1000
    .set SEC_UND,   0x0800         // FIQ takes what is left
    .section .text.boot, "ax"
    .global _thyra_secondary_start
_thyra_secondary_start:
    cpsid   if
    mrs     r0, cpsr
    bic     r0, r0, #0x1f
    orr     r0, r0, #0x13          // SVC
    msr     cpsr_c, r0

    // Low vectors (SCTLR.V clear) so VBAR is the one that counts, then
    // the kernel's own table: the same one the primary installs. The
    // alignment check goes too, in the same write rather than later in
    // Rust: unaligned accesses are what the compiler assumes it may
    // emit, and the faults would land before `init_cpu` ever runs.
    mrc     p15, 0, r0, c1, c0, 0
    bic     r0, r0, #0x2000        // V: vectors at VBAR, not 0xffff0000
    bic     r0, r0, #0x2           // A: no strict alignment checking
    mcr     p15, 0, r0, c1, c0, 0
    ldr     r0, =_vector_table
    mcr     p15, 0, r0, c12, c0, 0
    isb

    // Our index, from the slot the primary published and flushed to
    // DRAM. Bring-up is serialized, so one slot is exact; reading it
    // from a register the reset controller loaded would mean trusting
    // a value we did not write.
    ldr     r0, =_THYRA_PENDING_CORE
    ldr     r4, [r0]
    mcr     p15, 0, r4, c13, c0, 4 // TPIDRPRW: name this core

    ldr     r1, =_THYRA_SECONDARY_STACKS
    mov     r2, #SEC_BLOCK
    mla     r1, r4, r2, r1
    add     r1, r1, r2             // the top of this core's block

    mov     sp, r1                 // SVC, the mode we are already in
    sub     r1, r1, #SEC_SVC
    msr     cpsr_c, #0xd2          // IRQ mode, interrupts masked
    mov     sp, r1
    sub     r1, r1, #SEC_IRQ
    msr     cpsr_c, #0xd7          // Abort mode
    mov     sp, r1
    sub     r1, r1, #SEC_ABT
    msr     cpsr_c, #0xdb          // Undefined mode
    mov     sp, r1
    sub     r1, r1, #SEC_UND
    msr     cpsr_c, #0xd1          // FIQ mode
    mov     sp, r1
    msr     cpsr_c, #0xd3          // back to SVC

    mov     r0, r4
    bl      _thyra_secondary_main
2:  wfi
    b       2b
