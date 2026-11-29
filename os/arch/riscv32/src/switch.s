// Cooperative context switch and thread trampoline, RV32 without FP.
//
// Frame layout (64 bytes, keeps sp 16-aligned; matches init_stack in
// imp.rs): 0:ra 4:s0 8:s1 ... 48:s11, 52..63 pad. No f-registers: the
// cores this crate targets have no FPU (RV32IMAC).

    .section .text
.global _thyra_switch
// a0 = &mut prev_sp (written), a1 = next_sp. Call with IRQs masked.
_thyra_switch:
    addi    sp, sp, -64
    sw      ra, 0(sp)
    sw      s0, 4(sp)
    sw      s1, 8(sp)
    sw      s2, 12(sp)
    sw      s3, 16(sp)
    sw      s4, 20(sp)
    sw      s5, 24(sp)
    sw      s6, 28(sp)
    sw      s7, 32(sp)
    sw      s8, 36(sp)
    sw      s9, 40(sp)
    sw      s10, 44(sp)
    sw      s11, 48(sp)
    sw      sp, 0(a0)

    mv      sp, a1
    lw      ra, 0(sp)
    lw      s0, 4(sp)
    lw      s1, 8(sp)
    lw      s2, 12(sp)
    lw      s3, 16(sp)
    lw      s4, 20(sp)
    lw      s5, 24(sp)
    lw      s6, 28(sp)
    lw      s7, 32(sp)
    lw      s8, 36(sp)
    lw      s9, 40(sp)
    lw      s10, 44(sp)
    lw      s11, 48(sp)
    addi    sp, sp, 64
    ret

// First-run entry for a fresh thread: init_stack parks the entry fn in
// s0 and its argument in s1, and points ra here. If the entry function
// returns, the task exits cleanly. Interrupts stay off here: the kernel
// trampoline enables them after it releases the critical section the
// fresh thread inherits.
.global _thyra_thread_tramp
_thyra_thread_tramp:
    mv      a0, s1
    jalr    s0
    call    _thyra_task_exit
