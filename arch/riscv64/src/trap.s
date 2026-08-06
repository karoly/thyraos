// Trap entry (direct mode). Kernel-only, so traps reuse the interrupted
// stack. Frame: 256 bytes, slot i = 8*i holds x_i; slot 0 (x0) holds the
// exception PC and slot 2 (x2 = sp, implicit) holds the status register.
// Both must be per-thread state, because the scheduler can switch threads
// from inside this handler: each suspended thread parks a full trap frame
// plus its half-finished handler on its own stack.
//
// MMODE is set by the including global_asm! and selects the privilege
// level's CSRs. The K210 has no supervisor mode, so it assembles the
// m-variant; every other RISC-V target here runs under SBI in S-mode.

    .section .text
.balign 4
.global _trap_vector
_trap_vector:
    addi    sp, sp, -256
    sd      x1, 8(sp)
    sd      x3, 24(sp)
    sd      x4, 32(sp)
    sd      x5, 40(sp)
    sd      x6, 48(sp)
    sd      x7, 56(sp)
    sd      x8, 64(sp)
    sd      x9, 72(sp)
    sd      x10, 80(sp)
    sd      x11, 88(sp)
    sd      x12, 96(sp)
    sd      x13, 104(sp)
    sd      x14, 112(sp)
    sd      x15, 120(sp)
    sd      x16, 128(sp)
    sd      x17, 136(sp)
    sd      x18, 144(sp)
    sd      x19, 152(sp)
    sd      x20, 160(sp)
    sd      x21, 168(sp)
    sd      x22, 176(sp)
    sd      x23, 184(sp)
    sd      x24, 192(sp)
    sd      x25, 200(sp)
    sd      x26, 208(sp)
    sd      x27, 216(sp)
    sd      x28, 224(sp)
    sd      x29, 232(sp)
    sd      x30, 240(sp)
    sd      x31, 248(sp)
.if MMODE
    csrr    t0, mepc
    sd      t0, 0(sp)
    csrr    t0, mstatus
    sd      t0, 16(sp)
.else
    csrr    t0, sepc
    sd      t0, 0(sp)
    csrr    t0, sstatus
    sd      t0, 16(sp)
.endif

    call    riscv_trap_handler

    ld      t0, 16(sp)
.if MMODE
    csrw    mstatus, t0
.else
    csrw    sstatus, t0
.endif
    ld      t0, 0(sp)
.if MMODE
    csrw    mepc, t0
.else
    csrw    sepc, t0
.endif
    ld      x1, 8(sp)
    ld      x3, 24(sp)
    ld      x4, 32(sp)
    ld      x5, 40(sp)
    ld      x6, 48(sp)
    ld      x7, 56(sp)
    ld      x8, 64(sp)
    ld      x9, 72(sp)
    ld      x10, 80(sp)
    ld      x11, 88(sp)
    ld      x12, 96(sp)
    ld      x13, 104(sp)
    ld      x14, 112(sp)
    ld      x15, 120(sp)
    ld      x16, 128(sp)
    ld      x17, 136(sp)
    ld      x18, 144(sp)
    ld      x19, 152(sp)
    ld      x20, 160(sp)
    ld      x21, 168(sp)
    ld      x22, 176(sp)
    ld      x23, 184(sp)
    ld      x24, 192(sp)
    ld      x25, 200(sp)
    ld      x26, 208(sp)
    ld      x27, 216(sp)
    ld      x28, 224(sp)
    ld      x29, 232(sp)
    ld      x30, 240(sp)
    ld      x31, 248(sp)
    addi    sp, sp, 256
.if MMODE
    mret
.else
    sret
.endif
