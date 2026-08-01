// Boot entry. OpenSBI enters in S-mode: hartid in a0, dtb pointer in a1.
    .section .text.boot, "ax"
    .global _start
_start:
    la      sp, __stack_top

    // Zero .bss. a0/a1 (hartid, dtb) stay untouched all the way into kmain.
    la      t0, __bss_start
    la      t1, __bss_end
1:  bgeu    t0, t1, 2f
    sd      zero, 0(t0)
    addi    t0, t0, 8
    j       1b

2:  call    kmain
3:  wfi
    j       3b
