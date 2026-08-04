# Infineon XMC4700 Relax Kit

Single Cortex-M4F. Second MCU vendor; the port needed zero kernel
changes.

- **Console**: USIC0_CH0 (P1.5 TX / P1.4 RX, DX0B input) → the on-board
  J-Link virtual COM, **115200 8N1** (`picocom -b 115200 /dev/ttyACM1`;
  check `ls /dev/ttyACM*` when more than one board is attached).
- **Flash**: `cargo xtask run xmc [--example NAME]`. Uses SEGGER
  `JLinkExe` (loadbin to `0x0C000000`, the *uncached* flash alias) and
  falls back to probe-rs. probe-rs alone cannot attach to an **erased**
  XMC: its attach breakpoints the reset vector, which reads 0xFFFFFFFF.
- **Clock**: **144 MHz**, configured by `platform/src/clocks.rs` (12 MHz
  crystal ÷2 ×48 = 288 MHz VCO, ÷2 → fSYS; flash wait states first, then
  the K2 step-up 24→48→72→96→120→144 MHz from Infineon's own sequence).
  Bounded waits fall back to the boot clock rather than hanging.
  `board::PERIPH_HZ` (36.6 MHz, measured) remains the documented fallback
  value for that path.
- **Gotchas found on silicon** (all fixed in-tree):
  - Infineon's boot ROM sets `CCR.UNALIGN_TRP`; unaligned accesses that
    LLVM emits then fault. `arch/armv7em` clears it for every board.
  - USIC register offsets: take them from the CMSIS header
    (`XMC4700.h`). An earlier set was uniformly 8 bytes high, writing
    every field into its neighbour.
  - PSR bit 13 is TBIF (*transmit*), not a receive flag; using it as RX
    makes every printed byte look like a keystroke.
  - RX must be interrupt-driven **and** use the USIC receive FIFO (16
    entries here): the channel otherwise holds one byte, and anything
    typed while the console prints (interrupts masked) is lost.
  - `SCU_CLK.SLEEPCR.SYSSEL` defaults to "switch to fOFI on WFI", which
    stops SysTick once the system runs from the PLL: the kernel idles
    into a sleep nothing can wake it from. `clocks.rs` sets it to keep
    the PLL running through sleep. (Infineon's system file never touches
    this; their examples don't idle.)
- **microSD slot**: SDMMC controller at `0x4801C000`, a standard SDHCI
  register layout (unlike the STM32H7's own IP). The driver speaks the
  SD-card identification flow (CMD8 / ACMD41; the card *publishes* its
  RCA in CMD3's R6, where an eMMC has one assigned): same `BlockDevice`
  trait on top, different protocol underneath. Facts that matter:
  - Clocking: fSDMMC is the **USB clock**: `USBCLKCR` = main PLL ÷6 =
    48 MHz base; the SDHCI divider then makes 375 kHz (identification)
    and 24 MHz (data). Module enable needs `CLKSET.MMCCEN` plus the
    CGATCLR1/PRCLR1 MMCI bits.
  - Pins (CLK P3.6, CMD P3.5, DAT0 P4.0, DAT1 P1.6, DAT2 P1.7, DAT3
    P4.1) are **hardware-controlled** (`HWSEL` = HW0), not ALT-muxed:
    the controller owns direction and function; there is no ALT number
    to look up.
  - Status bits only latch if the `EN_INT_STATUS_*` enables are set
    first; a fresh controller reports nothing at all.
  - Registered as `sd0`, **read-only by policy**: the slot holds the
    user's own card, so this board has no `mkfs` and the write op
    refuses. Verified against a 64 GB SDXC (FAT32): mount, `ls`, `cat`,
    repeated multi-MB `fsum` runs with identical checksums, ~240 KB/s
    polled. Bench: `sdprobe` (CID name, capacity), `sddiag [blocks]`
    (bulk-read soak with controller state on failure).
- **Drivers**: USIC-UART, GPIO, SCU, CCU4 (µs timebase), FCE (CRC-32),
  DTS (die temperature), SDMMC (microSD). Shell bench: `now`, `crc`,
  `temp`, `sdprobe`, `sddiag`.
  - CCU4 needs **two** gates: the peripheral gate (CGATCLR0) *and* the
    CCU clock domain (`SCU_CLK.CLKSET.CCUCEN`); without the latter every
    register reads 0. Its slices also need the module prescaler started
    (`GIDLC.SPRB`), not just their idle bit cleared.
  - FCE's gate lives in **CGATCLR2** (bit 6), a different set from most
    peripherals. It computes CRC-32/MPEG-2, verified identical to the
    STM32 CRC unit on the same data (0x24964540).
  - DTS conversion is `T[°C] = (RESULT − 605) / 2.05` (datasheet V1.1
    §3.2.5), valid with `DTSCON.BGTRIM = 8`, `REFTRIM = 4`, which the
    driver programs. ±1 °C linearity, ±6 °C offset.
  Planned: ERU (pin interrupts, replacing the polled button), VADC,
  GPDMA, CAN, Ethernet.
- **Devices** (all hardware-verified, named by silkscreen label):
  `LED1` = P5.9, `LED2` = P5.8, `BUTTON1` = P15.13, `BUTTON2` = P15.12
  (buttons active low). Check them with `led` / `button` in the shell.
  - **P14/P15 are analog ports**: a pin there has its digital input stage
    disabled at reset (`PDISC`, which is read-only on ports 0 to 13 and
    writable only here), so a button on P15.x reads a constant level
    until the driver clears its PDISC bit. Both buttons are on P15.
