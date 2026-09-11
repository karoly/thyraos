// Trap entry (direct mode). Kernel-only, so traps reuse the interrupted
// stack. Frame: 432 bytes. Integer registers in slots 0..256 (slot i =
// 8*i holds x_i; slot 0 holds the exception PC, slot 16 the status
// register); the caller-saved FP set in 256..424. All must be
// per-thread state, because the scheduler can switch threads from
// inside this handler: each suspended thread parks a full trap frame
// plus its half-finished handler on its own stack.
//
// A trap arrives asynchronously and can land mid-FP-computation; the
// handler (and any thread preemption switches to) clobbers the
// caller-saved f-registers. switch.s preserves only the callee-saved
// fs0-fs11 for cooperative switches, so the trap frame must carry the
// caller-saved ft0-ft11/fa0-fa7 + fcsr, or an interrupted FP thread
// silently corrupts. FS is enabled at boot (see boot.s), so the fsd
// stores never trap.
//
// MMODE is set by the including global_asm! and selects the privilege
// level's CSRs. The K210 has no supervisor mode, so it assembles the
// m-variant; every other RISC-V target here runs under SBI in S-mode.

// Under fat LTO the integrated assembler drops the target's F/D features
// for module asm, rejecting the fsd/fld below; re-enable them explicitly,
// as switch.s does for the same reason. Without this the release profile
// (lto = true) will not build for this target at all, while debug does.
.option arch, +f, +d

    .section .text
.balign 4
.global _trap_vector
_trap_vector:
    addi    sp, sp, -432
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
    // Caller-saved FP set: ft0-ft7 (f0-f7), fa0-fa7 (f10-f17),
    // ft8-ft11 (f28-f31), then fcsr. The callee-saved fs0-fs11 are
    // switch.s's job on a preemption.
    fsd     f0, 256(sp)
    fsd     f1, 264(sp)
    fsd     f2, 272(sp)
    fsd     f3, 280(sp)
    fsd     f4, 288(sp)
    fsd     f5, 296(sp)
    fsd     f6, 304(sp)
    fsd     f7, 312(sp)
    fsd     f10, 320(sp)
    fsd     f11, 328(sp)
    fsd     f12, 336(sp)
    fsd     f13, 344(sp)
    fsd     f14, 352(sp)
    fsd     f15, 360(sp)
    fsd     f16, 368(sp)
    fsd     f17, 376(sp)
    fsd     f28, 384(sp)
    fsd     f29, 392(sp)
    fsd     f30, 400(sp)
    fsd     f31, 408(sp)
    frcsr   t1
    sd      t1, 416(sp)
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
    ld      t1, 416(sp)
    fscsr   t1
    fld     f0, 256(sp)
    fld     f1, 264(sp)
    fld     f2, 272(sp)
    fld     f3, 280(sp)
    fld     f4, 288(sp)
    fld     f5, 296(sp)
    fld     f6, 304(sp)
    fld     f7, 312(sp)
    fld     f10, 320(sp)
    fld     f11, 328(sp)
    fld     f12, 336(sp)
    fld     f13, 344(sp)
    fld     f14, 352(sp)
    fld     f15, 360(sp)
    fld     f16, 368(sp)
    fld     f17, 376(sp)
    fld     f28, 384(sp)
    fld     f29, 392(sp)
    fld     f30, 400(sp)
    fld     f31, 408(sp)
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
    addi    sp, sp, 432
.if MMODE
    mret
.else
    sret
.endif
