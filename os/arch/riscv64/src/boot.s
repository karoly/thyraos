// Boot entry.
//
// Under SBI (S-mode): OpenSBI enters with hartid in a0 and a dtb pointer
// in a1, having released only one hart.
//
// On a bare M-mode part such as the K210 there is no SBI: the boot ROM
// enters here with both harts running and neither argument set, so hart
// 1 is parked immediately and a0/a1 are meaningless.
    .section .text.boot, "ax"
    .global _start
_start:
.if MMODE
    // No SBI released a single hart, so park every hart but 0. They
    // wait on a software interrupt they will not get until SMP
    // bring-up exists for this part.
    csrr    t0, mhartid
    beqz    t0, 1f
0:  wfi
    j       0b
1:
    // At reset mstatus.FS is Off and every FP instruction traps; the
    // context switch and the trap frame both save f-registers, so the
    // first of either would die. Under SBI the firmware usually has
    // the FPU on already, but relying on its disposition is a silent
    // dependency: turn FS on explicitly here too. FS = Initial (01).
    li      t0, 0x2000
    csrs    mstatus, t0
.else
    // S-mode: same, via sstatus (FS occupies the same bits).
    li      t0, 0x2000
    csrs    sstatus, t0
.endif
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
