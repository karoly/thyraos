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

## The PLIC, and why this board still polls its console

A PLIC driver exists (`arch/riscv64/src/plic.rs`) and is proven on
QEMU riscv64, where console receive runs on interrupts and no polling
task exists at all. **On this board, reading a single PLIC register
from S-mode stalls the core.** Not a fault, not an ignored access: the
bus transaction never completes, and the core stops with the console
still holding whatever it had. So this board keeps the polled pump,
and does not probe.

How that was isolated, because the symptom is misleading. Running the
probe inline during boot produced a board that emitted nothing at all,
which reads as "the image is broken" and sent three attempts chasing
the wrong thing. Moving the probe into a task and varying only its
scheduling priority settled it:

| probe priority | result |
| --- | --- |
| 4, starved behind a suite helper at 3 | board healthy, shell answers, suite runs 71/71 |
| 1, runs six seconds after boot | board dies at six seconds, exactly when the probe's sleep expires |

Same image, same boot, one number different. The first thing the probe
does is *read* the threshold register, so this is not a dropped write.

**The cause is NOT established, and one obvious explanation is already
contradicted.** The tempting story is the T-Head delegation gate: on a
C906 the PLIC ignores S-mode until firmware sets a bit at offset
`0x1F_FFFC` that only M-mode can write, Linux carries this as
`thead,c900-plic`, and OpenSBI sets it in `thead_plic_plat_init`. The
symptom fits.

It cannot be the whole story, because **this board boots stock Linux,
and that Linux drives the same PLIC from S-mode.** If the bit were
never set, Linux would have no working interrupts either. So something
about our access differs from Linux's, rather than the controller
being closed to S-mode outright.

Candidates worth testing, cheapest first:

- **Paging.** ThyraOS runs with `satp = 0`, in bare mode. Linux runs
  with paging on and the PLIC mapped as a device. A C906 erratum
  around uncached device access in bare mode would produce exactly
  this.
- **PMP.** OpenSBI programs physical memory protection for S-mode. If
  the PLIC window is not granted, the result should be an access fault
  rather than a stall, but it is one register read to check whether we
  ever see a trap.
- **Access width or alignment**, which some T-Head peripherals are
  strict about.
- **Whether U-Boot's `go` leaves the machine in the state OpenSBI set
  up.** Linux is entered by `booti`, which is a different path.

The consequence stands whatever the cause turns out to be: **the PLIC
cannot be probed for on this SoC, because probing is itself fatal.** A
capability test that kills the board is not a capability test. So the
board polls, deliberately, until someone works out what Linux does
differently.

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
