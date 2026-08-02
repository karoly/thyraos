# STM32H745I-DISCO

Dual-core AMP: `cm7/` (Cortex-M7, flash bank 1) and `cm4/` (Cortex-M4,
flash bank 2) are separate images flashed together, sharing `board/`.

- **Console**: USART3 → ST-LINK V3E virtual COM, **460800 8N1**
  (`picocom -b 460800 /dev/ttyACM0`).
- **Flash**: `cargo xtask run disco [--example NAME]` — builds both
  images, combines them (bank1 + 0xFF pad + bank2), copies to the
  `DIS_H745XI` mass-storage drive, and verifies the programmer consumed
  the file. Reset: reflash, or the black B2 button.
- **Clocks**: 400 MHz CM7 / 200 MHz CM4 via PLL1 at VOS1 (direct SMPS),
  configured by `cm7/src/clocks.rs`; the CM4 learns its rate through
  shared SRAM before the boot handshake.
- **Cross-core**: SRAM3 (`0x3004_0000` CM7 / `0x1004_0000` CM4), MPU-mapped
  non-cacheable; EXTI software lines 0/1 are the doorbells.
- **Verified pin facts**: LEDs by silkscreen label — `LD6` = PI13,
  `LD7` = PJ2 — `B1` USER button = PC13 (active high), I2C4 on PD12/PD13
  with WM8994 @0x1a and FT5336 @0x38.
