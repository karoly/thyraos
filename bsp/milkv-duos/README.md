# Milk-V Duo S (SOPHGO SG2000, T-Head C906)

First RISC-V silicon target. Boots ROM → `fip.bin` (OpenSBI) → U-Boot →
ThyraOS in supervisor mode. That is the same environment QEMU `virt`
gives us, so `arch/riscv64` is unchanged (SBI timer, S-mode traps).

## Hardware setup

1. **Boot-mode switch to RV** so the C906 is the main processor (the SoC
   can boot its Cortex-A53 instead).
2. **microSD with Milk-V's official image**, which supplies OpenSBI +
   U-Boot. We only replace what U-Boot loads.
3. **Serial console** on the 40-pin header, 3.3 V, **115200 8N1**:

   | adapter | header |
   | --- | --- |
   | GND | pin 6 |
   | RX  | pin 8 (UART0 TX) |
   | TX  | pin 10 (UART0 RX) |

   If you have no USB-TTL dongle, `tools/disco-uart-bridge/` turns an
   STM32H745I-DISCO into one. Set `BAUD` to 115200 there first, because
   it defaults to the XpressReal's 460800.

## Build and run

```sh
cargo xtask run duos [--example shell]
```

With the serial console attached this is fully automated: xtask builds
`target/milkv-duos.bin`, interrupts U-Boot's autoboot, runs
`loady 0x80200000`, streams the image over Y-modem (≈6 s for 68 KB at
115200), then `go 0x80200000` and tails the console. No card swapping,
no network, and nothing written to storage. The image goes straight into
DRAM, which also makes a bad build harmless: power-cycle and the board is
untouched.

Set `THYRA_DUOS_TTY=/dev/ttyUSB0` if auto-detection picks the wrong port.

Without a console attached it just builds the image and prints the manual
route, which is to copy it to a FAT partition on the SD card **or the
on-board eMMC** and then, at the U-Boot prompt:

```
fatload mmc 0:1 0x80200000 milkv-duos.bin
go 0x80200000
```

(`booti` also works if the image is wrapped with a Linux header; `go` is
simpler and keeps OpenSBI's S-mode handoff intact.)

To make it permanent later, `setenv bootcmd` to those two commands and
`saveenv`, after which the board boots ThyraOS on power-up.

## Facts

| what | value | source |
| --- | --- | --- |
| console UART0 | `0x0414_0000`, `reg-shift = 2` (DW 16550, 32-bit spacing) | SG2000 device tree |
| timebase (CLINT mtime / SBI) | 25 MHz | SG2000 DT `timebase-frequency` |
| PLIC | `0x7000_0000` | SG2000 DT |
| CLINT | `0x7400_0000` | SG2000 DT |
| load address | `0x8020_0000` (OpenSBI owns the 2 MiB below) | boot layout |

| DRAM | 512 MB, DDR3-1866 | FSBL prints `DDR3-4G-BGA` / `Data rate=1866` |
| C906 clock | 1000 MHz declared, **1050 MHz measured** | `lscore` |

**UART0 is PLIC source 44**, confirmed against the SG2000 device tree
(`serial@04140000` carries `interrupts = <0x2c 0x04>`), not guessed.
The same tree gives `riscv,ndev = 0x65`, so 101 sources, and its
`interrupts-extended` pairs context 0 with M-mode and context 1 with
S-mode on hart 0.

## Gotchas found on silicon

- **U-Boot's prompt is `cv181x_c906#`**, not `=>`. Anything that catches
  the prompt has to match it, or it will sit *at* U-Boot deciding it
  failed. Interrupt autoboot by hammering **CR**: it stops the countdown,
  re-prints the prompt so the catch is detectable, and leaves no junk on
  the command line.
- **`go` calls the image as `entry(argc, argv)`**, not with OpenSBI's
  `(hartid, dtb)` pair that `boot.s` documents and that QEMU's direct
  `-kernel` entry really does provide. `a1` is an argument vector, so the
  platform reports no DTB rather than a plausible-looking junk pointer.
  A real one means asking U-Boot for `fdtcontroladdr`.
- **SBI SRST is not implemented** by this board's OpenSBI, so `reboot`
  cannot reset the SoC. The ecall returns an error and we say so instead
  of parking silently. It works in QEMU, so this only appears on silicon.
  The test harness knows this too, and asks for a power cycle rather than
  sending a `reboot` that would park the core.
- **`lscore` measures 1050 MHz where the datasheet says 1000.** The
  measurement is cycles-per-`time`-tick, so it is only as good as the
  25 MHz timebase constant; either the core runs slightly fast or the
  timebase is not exactly 25 MHz. It is worth resolving against the
  technical reference manual, because it is exactly the kind of
  discrepancy a hardcoded constant hides.

## The PLIC, and the day it cost

Console receive runs on interrupts through the PLIC. Getting there
took most of a day, and almost all of it was spent believing wrong
things, so the record is worth more than the result.

**The bug was one missing register read.** This is a Synopsys DW APB
UART, not a plain 16550, and it raises a "busy detect" interrupt that
the original 16550 has no concept of. Draining the receive FIFO does
not clear it; only reading the Synopsys status register at index
`0x1F` does. The T-Head PLIC latches its sources rather than following
the line, so an interrupt that is never cleared is re-raised the
instant the handler returns. Enable that source and the handler runs
forever, the kernel never returns to a thread, and the console dies
mid-sentence.

From the outside that is indistinguishable from a hung board, which is
how it was misdiagnosed twice: first as firmware never setting the
T-Head delegation bit, then as PLIC access stalling the core. Both
were symptom matches stated as conclusions. Neither survived contact
with a measurement.

**What actually settled it** was a scan that printed each address
BEFORE touching it, so silence itself carried information, run as a
task at a priority nothing could starve. It produced this, all six
reads completing:

| register | value | meaning |
| --- | --- | --- |
| `+0x4` priority[1] | `0x00000001` | the block reads fine from S-mode |
| `+0x1004` pending[32..63] | `0x00001000` | bit 12, so source 44, the UART, is asserting |
| `+0x2084` ctx1 enable[32..63] | `0x00000000` | but nobody enabled it, so claim returns 0 |
| `+0x201000` threshold ctx1 | `0x00000007` | firmware masked this context deliberately |
| UART `IIR` | `0x7` | Synopsys busy-detect |
| UART `USR` | `0x3` | reading it drops `IIR` to `0x1` |

The last two rows are the whole answer. Everything before them says
the controller was healthy all along.

Three lessons, all paid for:

- **Never test a console with the console.** Every silent run taught
  nothing because the instrument was the thing under test.
- **A diagnostic that the system can starve is not a diagnostic.** The
  first attempt sat at priority 4 behind a suite helper at 3 and never
  ran, and its silence was read as a hang.
- **Print before you touch, not after.** The address that never gets a
  value printed beside it is the one that killed you.

## Recovering a board with no bootable media

A Duo S with the eMMC variant ships **blank**, so the ROM prints
`PARAM1 magic (0x0)`, `Boot failed (8)` and watchdog-resets forever. That
is expected, not a fault. Two things make USB recovery work on Linux:

- **Stop ModemManager** (`sudo systemctl stop ModemManager`). The ROM's
  download port advertises itself as `Abstract (modem)/AT-commands`, so
  ModemManager probes it and eats the replies, so writes succeed and
  reads time out.
- **Pull both cables** to power-cycle. A USB-TTL adapter back-feeds the
  board through its TX line, so unplugging only the board's USB-C does
  not actually reset the SoC.

`sg_boot` (Rust, talks to the CVITek mask ROM over CDC-ACM) gets as far
as running the vendor FSBL and initialising DDR, but its `run` describes
the whole file as BL2. That is right for a raw bt0 and wrong for a
`fip.bin`, whose own header says BL2 is only 33 KB of 415 KB. The remaining stages are
listed in param2 (`CVLD02`) as `{checksum, offset, size, load_addr}`
records, which is more reliable than parsing the console: two cores share
the UART and interleave their output mid-request.

## Status

- [x] board + platform crates, image build via `cargo xtask run duos`
- [x] **first boot on hardware**: shell over UART0, preemptive 100 Hz
      scheduling on the C906, `arch/riscv64` unchanged from QEMU
- [x] **in the automated test matrix**: 71/71, both at boot and from the
      shell (`cargo xtask test duos`)
- [ ] PLIC driver + `kernel::irq::register` for interrupt-driven RX
- [ ] runtime FDT parsing into `hal::dt` nodes. Note that `go` does
      *not* hand us a DTB (see gotchas); get one via `fdtcontroladdr`
- [ ] SD/eMMC, Ethernet, WiFi/BT over SDIO
