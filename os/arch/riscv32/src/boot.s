// Boot entry, machine mode, RV32.
//
// The core resets here with nothing set up: no stack, no RAM that is
// necessarily alive (on an FPGA SoC the DRAM controller needs software
// initialisation before its first access), and this code possibly
// running in place from flash.
//
// The linker script owns the layout and gives this file four facts:
//
//   __boot_stack_top    a stack in memory that works at reset (on-chip
//                       SRAM), for the board's early hook
//   __copy_lma          where the image's RAM-resident part is stored
//   __copy_vma .. __copy_vma_end   where it must run
//   __bss_start .. __bss_end, __stack_top   as on every other target
//
// Sequence: interrupts off, boot stack, the board's _thyra_early hook
// (bring the RAM up; it runs from where it was loaded and must not
// touch RAM beyond the boot stack), copy the image into RAM if it was
// not loaded there, zero .bss, switch to the kernel stack, fence.i so
// the instruction stream sees the copied code, and enter kmain(0, 0).
// A board with nothing to bring up provides an empty hook.

    .section .text.boot, "ax"
    .global _start
_start:
    csrw    mie, zero
    csrci   mstatus, 8              // MIE
    la      sp, __boot_stack_top
    call    _thyra_early

    // Copy [__copy_vma, __copy_vma_end) from __copy_lma, word by word.
    la      t0, __copy_lma
    la      t1, __copy_vma
    la      t2, __copy_vma_end
    beq     t0, t1, 2f              // already running where it was linked
1:  bgeu    t1, t2, 2f
    lw      t3, 0(t0)
    sw      t3, 0(t1)
    addi    t0, t0, 4
    addi    t1, t1, 4
    j       1b

2:  // Zero .bss.
    la      t0, __bss_start
    la      t1, __bss_end
3:  bgeu    t0, t1, 4f
    sw      zero, 0(t0)
    addi    t0, t0, 4
    j       3b

4:  la      sp, __stack_top
    fence.i
    li      a0, 0
    li      a1, 0
    // kmain lives in the copied part, typically far from here: through
    // a register, not a pc-relative call that a relaxing linker might
    // shorten against the wrong origin.
    la      t0, kmain
    jalr    t0
5:  wfi
    j       5b
