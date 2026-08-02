# Infineon XMC4700 Relax Kit

Single Cortex-M4F. Second MCU vendor — the port needed zero kernel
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
  - PSR bit 13 is TBIF (*transmit*), not a receive flag — using it as RX
    makes every printed byte look like a keystroke.
  - RX must be interrupt-driven **and** use the USIC receive FIFO (16
    entries here): the channel otherwise holds one byte, and anything
    typed while the console prints (interrupts masked) is lost.
  - `SCU_CLK.SLEEPCR.SYSSEL` defaults to "switch to fOFI on WFI", which
    stops SysTick once the system runs from the PLL — the kernel idles
    into a sleep nothing can wake it from. `clocks.rs` sets it to keep
    the PLL running through sleep. (Infineon's system file never touches
    this; their examples don't idle.)
- **Drivers**: USIC-UART, GPIO, SCU, CCU4 (µs timebase), FCE (CRC-32),
  DTS (die temperature). Shell bench: `now`, `crc`, `temp`.
  Planned: ERU (pin interrupts, replacing the polled button), VADC,
  GPDMA, CAN, Ethernet.
- **Unverified**: LED pins (P5.9/P5.8) and button (P15.13) come from the
  board manual and have not been exercised — run `--example hal-demo`
  and watch for a blinking LED / button response.
