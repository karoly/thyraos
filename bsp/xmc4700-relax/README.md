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
- **Clock**: `PERIPH_HZ = 36.6 MHz` — MEASURED (tick counting over 60 s;
  baud-scanning a 0x55 stream), not the 24 MHz `OFI_FREQUENCY` implies.
  Explicit PLL bring-up to 144 MHz is the follow-up.
- **Gotchas found on silicon** (all fixed in-tree):
  - Infineon's boot ROM sets `CCR.UNALIGN_TRP`; unaligned accesses that
    LLVM emits then fault. `arch/armv7em` clears it for every board.
  - USIC register offsets: take them from the CMSIS header
    (`XMC4700.h`). An earlier set was uniformly 8 bytes high, writing
    every field into its neighbour.
  - PSR bit 13 is TBIF (*transmit*), not a receive flag — using it as RX
    makes every printed byte look like a keystroke.
  - No receive FIFO: RX must be interrupt-driven, and typing faster than
    ~20 ms/char can still drop characters while the console prints.
    Enabling the USIC's 64-entry FIFO is the follow-up.
- **Unverified**: LED pins (P5.9/P5.8) and button (P15.13) are from the
  board manual but have not been exercised yet.
