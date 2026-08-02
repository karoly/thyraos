# Milk-V Duo S (SOPHGO SG2000, T-Head C906)

First RISC-V silicon target. Boots ROM → `fip.bin` (OpenSBI) → U-Boot →
ThyraOS in supervisor mode — the same environment QEMU `virt` gives us,
so `arch/riscv64` is unchanged (SBI timer, S-mode traps).

## Hardware setup

1. **Boot-mode switch to RV** so the C906 is the main processor (the SoC
   can boot its Cortex-A53 instead).
2. **microSD with Milk-V's official image**, which supplies OpenSBI +
   U-Boot. We only replace what U-Boot loads.
3. **Serial console** — 40-pin header, 3.3 V, **115200 8N1**:

   | adapter | header |
   | --- | --- |
   | GND | pin 6 |
   | RX  | pin 8 (UART0 TX) |
   | TX  | pin 10 (UART0 RX) |

   No USB-TTL dongle? `tools/disco-uart-bridge/` turns an STM32H745I-DISCO
   into one — set `BAUD` to 115200 there first (it defaults to the
   XpressReal's 460800).

## Build and run

```sh
cargo xtask run duos [--example shell]
```

With the serial console attached this is fully automated: xtask builds
`target/milkv-duos.bin`, interrupts U-Boot's autoboot, runs
`loady 0x80200000`, streams the image over Y-modem (≈6 s for 68 KB at
115200), then `go 0x80200000` and tails the console. No card swapping,
no network, nothing written to storage — the image goes straight into
DRAM, which also makes a bad build harmless: power-cycle and the board is
untouched.

Set `THYRA_DUOS_TTY=/dev/ttyUSB0` if auto-detection picks the wrong port.

Without a console attached it just builds the image and prints the manual
route — copy it to a FAT partition on the SD card **or the on-board
eMMC** and, at the U-Boot prompt:

```
fatload mmc 0:1 0x80200000 milkv-duos.bin
go 0x80200000
```

(`booti` also works if the image is wrapped with a Linux header; `go` is
simpler and keeps OpenSBI's S-mode handoff intact.)

To make it permanent later, `setenv bootcmd` to those two commands and
`saveenv` — then the board boots ThyraOS on power-up.

## Facts

| what | value | source |
| --- | --- | --- |
| console UART0 | `0x0414_0000`, `reg-shift = 2` (DW 16550, 32-bit spacing) | SG2000 device tree |
| timebase (CLINT mtime / SBI) | 25 MHz | SG2000 DT `timebase-frequency` |
| PLIC | `0x7000_0000` | SG2000 DT |
| CLINT | `0x7400_0000` | SG2000 DT |
| load address | `0x8020_0000` (OpenSBI owns the 2 MiB below) | boot layout |

**VERIFY at bring-up**: the UART0 PLIC source number (44 is the current
guess) — it only matters once interrupt-driven RX replaces the polling
pump.

## Status

- [x] board + platform crates, image build via `cargo xtask run duos`
- [ ] first boot on hardware (shell prompt over UART0)
- [ ] PLIC driver + `kernel::irq::register` for interrupt-driven RX
- [ ] runtime FDT parsing (U-Boot passes a DTB in `a1`; `BootInfo::dtb`
      already carries it) into `hal::dt` nodes
- [ ] SD/eMMC, Ethernet, WiFi/BT over SDIO
