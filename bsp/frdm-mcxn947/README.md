# NXP FRDM-MCXN947 (MCXN947VDF)

Dual Cortex-M33 with TrustZone, core 0 running ThyraOS; core 1 stays
in reset for now. Fourth Cortex-M vendor family in the tree and the
third ARMv8-M part, after the Thingy:53 and the LPCXpresso55S69, whose
port this one follows closely: the MCX N is an LPC55 that went to a
Kinetis school (LPC-style SYSCON gates and Flexcomm clock muxes, but
an SCG for the main clock, per-port PCR pin muxing, Kinetis GPIO, and
an LPUART inside each LP_FLEXCOMM).

- **Console**: LP_FLEXCOMM 4 as an LPUART on P1.8 (TX) / P1.9 (RX),
  both function 2, to the on-board MCU-Link's virtual COM port at
  **115200 8N1**, clocked from the 12 MHz FRO (OSR 25, SBR 4, 0.16 %
  off). On macOS the port is `/dev/cu.usbmodem<serial>` and the serial
  number is the probe's.
- **Flash**: `cargo xtask run mcxn [--example NAME]`. The MCU-Link
  runs **CMSIS-DAP** firmware, so the harness's J-Link path is skipped
  and probe-rs does the work (`--chip MCXN947`). The boot ROM accepts a
  plain image with vector-table words 8, 9, 10 and 13 zero, as the LPC
  does, and the arch crate emits zeros there.
- **Clock**: the ROM hands core 0 over on the **12 MHz FRO** (SCG
  `CSR.SCS` 2, `AHBCLKDIV` 0, read on silicon before the first image
  ran) with FRO_HF already running at 48 MHz. The platform selects
  **FRO_HF at 48 MHz** as the main clock at the reset voltages, one
  flash wait state (`FMU0 FCTRL.RWSC` 1), which is NXP's own
  `BOARD_BootClockFROHF48M` for this board; `uptime` against a wall
  clock agrees. 150 MHz on PLL0 needs the SPC's over-drive voltage
  sequence first and is not done. A probe-rs reset does not reset the
  SCG, so after the first image the boot line reports whatever the
  previous image selected. `cat /dev/clk` prints the selectors.
- **The SRAM trap**: RAMA, the first 32 KiB at 0x2000_0000, and SRAMX
  at 0x0400_0000 are the ECC-protected blocks, and the ROM leaves
  their controllers' **automatic clock gating on** (`SYSCON
  AUTOCLKGATEOVERRIDEC` 0 while `AUTOCLKGATEOVERRIDE` is 0xFFFF for
  RAMB to RAMH; `ECC_ENABLE_CTRL` 3). In that state a **byte store to
  a RAMA word is lost** whenever the running thread's stack is also in
  RAMA (MEASURED: every iteration of a store-store-read probe fails on
  a RAMA stack and none on any other stack; word stores are fine), and
  a byte store to SRAMX hung the core. The kernel met it as the suite
  stalling after its first test with a thread Ready in the table but
  absent from the ready mask: the scheduler's `state` and `on_core`
  bytes share a word, and the helper's stack was in RAMA. The platform
  sets bits 31 and 30 of `AUTOCLKGATEOVERRIDEC` before anything else
  runs (`syscon::sram_gating_off`), after which the same probe is
  clean on both blocks and the suite passes with the kernel linked
  from 0x2000_0000. NXP's errata sheet (MCXNx4x_0P02G, ERR051379)
  names this gating-plus-ECC combination for misaligned reads; the
  lost byte writes are not in it. Linking above RAMA was the
  experiment that isolated the block.
- **Memory**: flash 0 to 0xC0000 for core 0 (NXP's split; core 1's
  image would follow at 0xC0000, and the second 1 MiB block is
  untouched), the first 312 KiB of the 416 KiB main SRAM, the rest
  left for core 1. The board builds in debug like the other single
  kernel boards.
- **Board devices**: the RGB LED's three dies (RED P0.10, GREEN P0.27,
  BLUE P1.2, active low) through `led`, the two user buttons (SW2
  P0.23, SW3 P0.6, active low, on-chip pull-ups) through `button`; a
  button's edge wait polls, there being no pin-interrupt driver yet.
- **Suite**: 72/72 (`cargo xtask test mcxn`), unoptimised at 48 MHz:
  context switch 92 us (4452 cycles), IRQ latency 15 us, critical
  section 12 us, loaded jitter 0, tick deviation 0.
- **NVIC**: 160 lines (ICTR 4), the arch table covers 150; the console
  is line 39. MPU has 8 regions and is off; the SAU is off and every
  interrupt is Secure, as the ROM leaves them.

Next: pin interrupts, a microsecond timer (CTIMER or OSTIMER), the
SPC over-drive sequence and PLL0 for 150 MHz, core 1 as the AMP peer,
and the rest of the part, each proven here first.
