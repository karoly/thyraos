// SDRAM bring-up, before anything touches the SDRAM: the board's
// _thyra_early hook (arch/riscv32 boot.s calls it from the boot stack
// in SRAM). It runs in place from flash and uses no memory at all,
// only registers, so it can neither depend on the SDRAM nor on the
// code that will be copied into it.
//
// The sequence is LiteX's for this PHY and module, as its build
// generates it (software/include/generated/sdram_phy.h,
// init_sequence(), for GENSDRPHY with an IS42S16160 at CL2), followed
// by what LiteX's own BIOS does next: hand the controller back to
// hardware. DFII is the controller's software port; DFII_BASE comes in
// from the board tree as a const operand.

.equ DFII_CONTROL,       0x00
.equ DFII_COMMAND,       0x04
.equ DFII_COMMAND_ISSUE, 0x08
.equ DFII_ADDRESS,       0x0c
.equ DFII_BADDRESS,      0x10

.equ CTRL_SEL,     0x01
.equ CTRL_CKE,     0x02
.equ CTRL_ODT,     0x04
.equ CTRL_RESET_N, 0x08
.equ CMD_CS,  0x01
.equ CMD_WE,  0x02
.equ CMD_CAS, 0x04
.equ CMD_RAS, 0x08

// Issue one command with address `addr` to bank 0.
.macro dfii_cmd addr, cmd
    li      t1, \addr
    sw      t1, DFII_ADDRESS(t0)
    sw      zero, DFII_BADDRESS(t0)
    li      t1, \cmd
    sw      t1, DFII_COMMAND(t0)
    li      t1, 1
    sw      t1, DFII_COMMAND_ISSUE(t0)
.endm

// Spin `n` iterations: LiteX's cdelay(n), which is n loop turns. The
// waits only need to be at least as long as LiteX's; at 50 MHz from
// flash these are far longer.
.macro delay n
    li      t1, \n
1:  addi    t1, t1, -1
    bnez    t1, 1b
.endm

    .section .text.early, "ax"
    .global _thyra_early
_thyra_early:
    li      t0, {dfii}

    // Bring CKE high.
    sw      zero, DFII_ADDRESS(t0)
    sw      zero, DFII_BADDRESS(t0)
    li      t1, CTRL_CKE | CTRL_ODT | CTRL_RESET_N
    sw      t1, DFII_CONTROL(t0)
    delay   20000

    dfii_cmd 0x400, CMD_RAS | CMD_WE | CMD_CS            // precharge all
    dfii_cmd 0x120, CMD_RAS | CMD_CAS | CMD_WE | CMD_CS  // mode register, reset DLL, CL=2, BL=1
    delay   200
    dfii_cmd 0x400, CMD_RAS | CMD_WE | CMD_CS            // precharge all
    dfii_cmd 0x000, CMD_RAS | CMD_CAS | CMD_CS           // auto refresh
    delay   4
    dfii_cmd 0x000, CMD_RAS | CMD_CAS | CMD_CS           // auto refresh
    delay   4
    dfii_cmd 0x020, CMD_RAS | CMD_CAS | CMD_WE | CMD_CS  // mode register, CL=2, BL=1
    delay   200

    // Hand the controller to hardware: from here the SDRAM is memory.
    li      t1, CTRL_SEL
    sw      t1, DFII_CONTROL(t0)
    ret
