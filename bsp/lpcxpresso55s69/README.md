# NXP LPCXpresso55S69 (LPC55S69-EVK, revision A2)

Dual Cortex-M33 with TrustZone; core 0 only for now. Third Cortex-M
vendor in the tree, the second ARMv8-M part after the Thingy:53.

- **Console**: Flexcomm 0 as a USART on P0.30 (TX) / P0.29 (RX), both
  function 1, to the on-board LPC-Link2's virtual COM port at
  **115200 8N1**. On macOS the port is `/dev/cu.usbmodem<serial>` and
  the serial number is the probe's.
- **Flash**: `cargo xtask run lpc [--example NAME]`. The LPC-Link2 on
  this revision runs **CMSIS-DAP** firmware, so the harness's J-Link
  path is skipped and probe-rs does the work (`--chip LPC55S69JBD100`).
- **Clock**: **48 MHz as the boot ROM leaves it**, which is FRO_HF at
  96 MHz through an AHB divider of two (MAINCLKSELA 3, MAINCLKSELB 0,
  AHBCLKDIV 1, read on silicon). Not the 12 MHz FRO that NXP's FRO12M
  board configuration reads as if it were the reset state: the first
  image assumed that and its tick ran four times fast, caught by
  `uptime` against a wall clock. The core now decodes the selectors at
  boot and arms SysTick from what it finds, and prints them. Running
  the full 96 MHz or the PLL comes later, each with its own flash
  wait-state and core-voltage rules. The console is unaffected by any
  of this: Flexcomm 0 is clocked from the 12 MHz FRO directly
  (FCCLKSEL0 = 2), which is why it was readable even while the tick was
  wrong.
- **Facts, and where they are from**: every address, bit and pin is
  from `LPC55S69_cm33_core0.h` and the LPCXpresso55S69 board files in
  NXP's MCUXpresso SDK. Verified on silicon so far: the console both
  ways, the boot-time clock decode, the 100 Hz tick against a wall
  clock, `reboot` (a plain SYSRESETREQ comes back through the ROM),
  flashing with probe-rs, the RGB LED (`led 0 on` lights red, so the
  LEDs are active-low as board.h's `LOGIC_LED_ON 0` says), all three
  buttons through their on-chip pull-ups (SW3 reads pressed while
  held, SW1 and SW2 released), and the platform shell (`ls /dev`,
  `/dt`) in the `--example shell` image. probe-rs's separate `reset` step afterwards
  reports `Dap(FaultResponse)` and can be ignored: the download's own
  reset has already restarted the board by then.
- **Two things seen before the first image was even built**:
  - The resident NXP firmware is a TrustZone-secure build (initial
    stack pointer 0x3000_8000, reset vector 0x1000_0145: both secure
    aliases), and with it in place the debug port answers FAULT to any
    non-secure-attributed memory access. probe-rs reads the secure
    aliases (0x1... flash, 0x3... RAM) fine and the SCS fine. Plain SDK
    images link at 0x0 and boot on this kit, so ours does too.
  - The boot ROM reads vector-table words 8, 9, 10 and 13 as the image
    header and boots a plain image only if the type word (offset 0x24)
    is zero. The arch crate now emits zeros in those reserved slots,
    where it used to place its "unhandled" reporter.

Planned: FROHF/PLL clocks, the second core, PINT for buttons, and the
peripherals worth `/dev` entries (RTC, CTIMER, DMA, CRC, RNG, ADC).
