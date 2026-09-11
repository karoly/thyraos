# STM32H745I-DISCO

Dual-core AMP: `m7/` (Cortex-M7, flash bank 1) and `m4/` (Cortex-M4,
flash bank 2) are separate images flashed together, sharing `board/`.

The board's wiring is data: `board.dts` here is the source of truth,
compiled at build time (`board/build.rs` runs `thyra-dtc`) into the
consts the board crate exports. Change a pin fact in the tree and the
build regenerates; break the tree and the build fails with a line
number.

- **Console**: USART3 → ST-LINK V3E virtual COM, **460800 8N1**
  (`picocom -b 460800 /dev/ttyACM0`).
- **Flash**: `cargo xtask run disco [--example NAME]` builds both
  images, combines them (bank1 + 0xFF pad + bank2), copies to the
  `DIS_H745XI` mass-storage drive, and verifies the programmer consumed
  the file. Reset: reflash, or the black B2 button.
- **Clocks**: 400 MHz M7 / 200 MHz M4 via PLL1 at VOS1 (direct SMPS),
  configured by `m7/src/clocks.rs`; the M4 learns its rate through
  shared SRAM before the boot handshake.
- **Cross-core**: SRAM3 (`0x3004_0000` M7 / `0x1004_0000` M4), MPU-mapped
  non-cacheable; EXTI software lines 0/1 are the doorbells.
- **Verified pin facts**: LEDs by silkscreen label (`LD6` = PI13,
  `LD7` = PJ2), `B1` USER button = PC13 (active high), I2C4 on PD12/PD13
  with WM8994 @0x1a and FT5336 @0x38. From the M5.2 wave: Arduino D5 =
  PA8 = TIM1_CH1 (AF1, the PWM bench pin), PA4 = DAC1_OUT1 =
  ADC1_INP18 (routed nowhere, hence the wireless DAC loopback), eMMC
  on SDMMC1 (CK PC12, CMD PD2, D0 PC8, all AF12; D1-D7 unused so far),
  QSPI NOR id path CLK=PF10/AF9, NCS=PG6/AF10, IO0=PD11/AF9,
  IO1=PF9/AF10. Neither LED pin reaches any timer (LTDC only), which
  is why the PWM proof samples PA8 instead of dimming an LED.
- **Core lifecycle (AMP control)**: the M4 holds in a boot gate
  (shared-SRAM slot, offsets in `board.dts`) until the M7 releases it;
  `core` / `core stop` / `core start` / `core restart` drive it from the
  shell. Stopping restarts the peer into the held gate via a soft
  restart (`armv7em::restart`): jump to the reset vector after undoing
  everything a real reset would undo. Each item on that list was a
  silicon-found bug: MPU stack guards fault the fresh .bss zeroing,
  a doorbell IRQ pending from the old life gets masked as spurious
  before the handler exists, a stale PendSV would context-switch with
  no scheduler, thread mode must leave PSP for MSP, and PRIMASK must
  end clear because the cold-boot path never executes `cpsie`. The
  `heartbeat` task proves scheduler+SysTick on every M4 boot.
- **Peer control channel**: versioned request/reply + data channels in
  shared SRAM (`comm.rs`): `spawn /mnt/emmc0/<app>` streams an app image
  into the M4's own loader (it picks the address; the M7 never knows
  the peer's memory map), `kill c1 <id>` kills by its `ps` row. Servers
  drain stale requests at boot so a queued restart cannot loop a fresh
  kernel; the sender's pushes are bounded so a dead peer cannot wedge
  the shell.
- **Storage**: 4 GB Micron eMMC (`sdinfo`/`sdread`), MT25TL01G QSPI
  NOR (`flashid`). There is no µSD slot on this board. The eMMC is the
  board's **root**, mounted at `/` before the first prompt, because it
  is soldered down and so is always the same volume. A board whose eMMC
  has never been formatted says so at boot and comes up anyway; the
  one-time setup is `mkfs emmc0 yes`, a reboot, then
  `cargo xtask apps disco` from the host to fill `/bin`. Until then the
  commands that are programs (`ps`, `stacks`, `kill`, `echo`, `uptime`)
  are not there, and a mistyped word says why.
- **Display**: the RK043FN48H 480x272 panel on LTDC, RGB565
  framebuffer at the base of SDRAM, pixel clock from PLL3R at 9.64 MHz
  (HSI/8 x100 /83; ST reaches the same frequency from HSE). DMA2D does
  fills and copies. `lcd` paints color bars and proves the scan
  without eyes: raster line counter advancing, FIFO underrun clear,
  and it stays clear even with the `sdram` memtest hammering the same
  chip mid-scan-out. LCD_DISP is PD7; the backlight has no GPIO on
  this board (UM2488 table 11), and the BSP's PK0/PK7 defines for it
  are stale, trust the UM.
- **GUI**: `gui` runs the `thyra-gui` immediate-mode demo,
  double-buffered across two SDRAM framebuffers with vblank flips;
  DMA2D backs every fill through the library's Surface trait. Text is
  IBM Plex Sans, rasterized ON the M7 by the library's own TrueType
  engine (gamma-correct AA, glyph cache in a 33 KB static); widgets:
  buttons, textbox + keypad, drag-scrollable list, line chart, pie
  chart, live fps readout: a confirmed 60 fps, vblank-synced and
  tear-free (the demo waits for flip_pending() to clear before
  repainting the freed buffer). The library is dependency-free and
  builds for every target in the tree. Silicon lessons recorded where
  they bit: outline decode buffers must not live on task stacks (the
  MPU guard caught it), monomorphized drawing code compiles in the
  CALLING crate's profile (hence the dyn Surface layer), and the
  frame profiler is what finally convicted the i2c busy-gate bug.
- **Touch**: FT5336 at I2C4 `0x38`, no init needed (powers up in
  working mode). `touch` verifies the chip id then polls for 10 s
  printing points (12-bit panel coordinates); driver is bus-generic in
  `drivers/src/ft5336.rs`. Interrupt line LCD_INT = PG2, unused so
  far (polled). Coordinate orientation still needs a finger on a
  known corner to confirm.
- **SDRAM**: 8 MB at `0xD000_0000`, an MT48LC4M32B2 (128 Mbit x32) on
  FMC bank 2 wired 16 bits wide, SDCLK 100 MHz, CAS 3. `sdram` brings
  it up and pattern-tests 64 KB; `sdram full` sweeps all 8 MB (2M
  words x 2 passes verified clean on silicon 2026-08-06, which also
  proves refresh: each word idles for the whole write phase, well past
  the 64 ms retention window). Bank 2 trap: SDCLK/RBURST/RPIPE and
  TRC/TRP live only in the bank 1 registers. This is the future LCD
  framebuffer, so `lsmem` lists it.
- **RTC**: the LSE 32.768 kHz crystal is fitted and starts; time
  survives reflashes and watchdog resets (backup domain).
- **Clock note**: PLL1's Q output runs at 100 MHz as the SDMMC kernel
  clock (D1CCIPR reset mux); QUADSPI runs from hclk3/8 = 25 MHz.
