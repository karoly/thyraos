# ThyraOS

A real-time operating system written from scratch in Rust, with no
external dependencies, not even in the proc macros. One portable kernel
core runs on five architectures (ARMv6-M, ARMv7E-M, ARMv7-A, ARMv8-A,
RISC-V),
and every feature is proven on silicon through a shell command and a
72-case validation suite before it counts as done.

| target | arch | status |
| --- | --- | --- |
| QEMU `virt`, two of them | aarch64, riscv64 | all features; the regression targets in the automated suite matrix. 72/72 |
| STM32H745I-DISCO | ARMv7E-M (M7 + M4) | primary target: 400 MHz dual-core AMP, full driver wave, FAT filesystem on eMMC, loadable apps. 71/71 |
| XMC4700 Relax Kit | ARMv7E-M (M4) | second MCU vendor: 144 MHz PLL, driver bench, microSD read-only, clock self-measured against its 32 kHz crystal. 71/71 |
| PICO-PI-IMX7 (i.MX7D) | ARMv7-A (2 × A7 + M4) | first A-profile port: U-Boot chainload, caches and PMU measurement, 3.3 µs context switch. The M4 runs its own kernel instance from DDR under A7 lifecycle control. 71/71 |
| Milk-V Duo S | RISC-V (T-Head C906) | first RISC-V silicon: shell over UART0, chainloaded into DRAM by U-Boot. 71/71 |
| XpressReal T3 (RTD1619B) | ARMv8-A, 4 × A55 | EL2 boot with its own MMU, GICv3, MMU stack guards, and **SMP**: one kernel scheduling all four cores. 71/71 |
| STEVAL-FKI433V2 on NUCLEO-L053R8 | ARMv6-M (Cortex-M0+) | the smallest: 64 kB of flash, **8 kB of RAM**, and no atomic read-modify-write in the architecture at all. Boots, ticks and schedules; no shell (it would not fit). The S2-LP radio answers over its own SPI master; the image sweeps the 433 MHz band and runs a HomeLink remote the car can learn, on B1 |

Highlights: preemptive fixed-priority scheduling with priority
inheritance; SMP on four cores and AMP with typed cross-core channels,
a boot gate, remote spawn and kill; loadable applications behind a
versioned ABI table, so a program on disk is a shell command; from-scratch FAT16/32, exFAT and littlefs filesystems, the last two
verified against their reference tools; stack guards with per-thread fault
recovery on both the MPU and the MMU; and a certification-style
validation suite with hard timing fences, run across the whole board
matrix by one command.

## Quick start

```sh
cargo xtask run aarch64 --example shell   # boot in QEMU (ctrl-a x quits)
cargo xtask run disco                     # build BOTH H745 images, flash, tail
cargo xtask run xmc --example shell       # XMC4700 over J-Link
cargo xtask run pico --example suite      # i.MX7: chainload via U-Boot Y-modem
cargo xtask test all                      # the validation matrix, one command
```

A plain `cargo xtask run <board>` boots the board to a shell. Passing
`--example NAME` builds an example from `projects/examples/thyraos` instead (the
demos, the benches, the validation suite); your own solution is a
project you add under `projects/`.

### What you need installed

| for | tool | notes |
| --- | --- | --- |
| everything | Rust via rustup | cross targets install themselves on first build |
| QEMU targets | `qemu-system-aarch64`, `qemu-system-riscv64` | no board required |
| STM32H745I-DISCO | nothing beyond a USB cable | it enumerates as a mass-storage drive and is flashed by file copy |
| XMC4700 | SEGGER J-Link tools, or probe-rs | the harness tries `JLinkExe` first, then `probe-rs` |
| i.MX7, Duo S, T3 | a 3.3 V USB-TTL serial adapter | the image is streamed into DRAM over Y-modem, so nothing is written to storage |

Console speeds are 460800 on the DISCO and the T3, and 115200 on the
XMC, the i.MX7 and the Duo S. The harness knows them; you need them
only when attaching a terminal by hand.

## What ThyraOS is, and what it is not

It is a statically allocated real-time kernel for systems where you own
the whole machine. There is **no heap**: every thread, stack, queue and
buffer is a `static` sized at compile time, so there is nothing to
fragment and no allocation that can fail at an awkward moment. There is
no virtual memory and no process isolation; loadable applications share
the kernel's address space and are contained by stack guards and the
ABI table rather than by hardware separation. It is not POSIX and does
not aim to be.

The limits are fixed at compile time and are deliberately small:

| limit | value | where |
| --- | --- | --- |
| threads per image | 24, including one idle thread per core | `sched::MAX_THREADS` |
| cores per kernel | 4 | `sched::MAX_CORES` |
| priorities | 0 to 255, lower is more urgent; 255 is the idle priority | `sched::IDLE_PRIO` |
| loaded applications | 4 at once, sharing one arena | `loader::MAX_APPS` |
| scheduler tick | 100 Hz | `kernel::timer` |

Thread-table size is not free: `pick` walks a ready bitmask rather than
the whole table precisely because it once was. See
[docs/testing.md](docs/testing.md) for the measurements.

## What it takes to run

Measured from images in this tree, release builds, smallest first.

| configuration | flash | RAM | measured on |
| --- | --- | --- | --- |
| kernel, arch, console, one task, `tiny` | 22.4 kB | 6.7 kB | `stm32l053-cpu` (Cortex-M0+, 8 kB of RAM in total; 2 kB of that is the task's own stack) |
| kernel, arch, console, one task | 24.5 kB | 12.7 kB | `thingy53-net` (nRF5340 network core) |
| the above plus an interactive shell | ~50 kB | ~40 kB | the shell's task stack is 24.8 kB of it |
| plus the file and device userland, and loadable programs | 98 kB | 55 kB | `lpc55s69-core0` |
| a board with everything on | 269 kB | 121 kB | `mcxn947-core0`: Ethernet, AMP, drivers, a root filesystem |

The kernel's own floor is about 8.4 kB of RAM before any application
task: the thread table (1,440 bytes, 24 slots of 60), the
software-timer service task (4,352), two fault stacks (2,048) and the
console's input buffer (512).

Above that, what costs is stacks rather than code. The shell's task is
24.8 kB on its own, because debug builds turn the filesystem write
paths into deep chains of unoptimised generic code: one `cp` ran the
high-water mark to 16.3 kB on the XMC4700. Loadable programs share a
32 kB arena, and each mount slot costs 5,120 bytes of littlefs buffers
whatever the size of the volume.

Budget for the debug numbers, not these: every bench board runs
unoptimised, and the same MCXN image is 269 kB built for release and
762 kB built for the bench.

The kernel's floor is not fixed: the `tiny` feature scales the four
statics that make it up (thread table, timer service stack, console
buffer) for a part whose whole RAM is a few kilobytes. The row above is
that floor on an 8 kB part, with about 2.9 kB left for the interrupt
stack and more tasks.

The hardware asks for little: a 32- or 64-bit core with a periodic
timer interrupt and a UART. armv6-m, armv7e-m, armv8-m, armv7-a,
aarch64 and riscv64 all run today, and ARMv6-M needs no atomic
read-modify-write instructions, since it has none. An MPU is used for stack guards where one
exists and is not required. No MMU is needed, and there is no
allocator anywhere in the system.

## Layout

Six directories sit at the top level. `os/` is the operating system
itself: `os/kernel` the portable core, `os/arch/*` boot, vectors and the
context switch per instruction set, `os/hal` the traits and device-tree
vocabulary, `os/drivers` the vendor driver families, `os/platform` the
file and device namespace with the Unix file commands, `os/api` the
application ABI, `os/cmd` the command registry (a zero-dependency leaf
any crate uses to declare a command) and `os/shell` the interactive
console built on it, the filesystems under `os/fs/` (a shared vocabulary
crate with the FAT family and littlefs beside it), then `os/net`,
`os/wpa`, `os/fdt`, `os/gui`. `projects/` holds buildable images. `projects/examples/thyraos`
is the cross-board examples, benches and validation suite;
`projects/examples/boards/` is one showcase app per board, each
exercising that board's full feature set; a custom solution is a
sibling project under `projects/`.
`apps/` holds the loadable applications: the `hello` and `top` demos,
the `echo` and `led` commands, and
`shell`, the shell as an application over the ABI. `bsp/<board>/` is a
`board.dts` plus one
image crate per core, with `bsp/current` compiling whichever board is
selected. `tools/` is the host side: `xtask` the build, flash and test
automation, `dtc` the device-tree compiler, `suite-report` the suite
parser. `docs/` is the documentation.

![The crates and how they depend on each other](docs/diagrams/repo-structure.svg)

For how the system is put together at run time rather than on disk, see
[the runtime architecture](docs/os.md#architecture-notes).

## Documentation

Start at [docs/README.md](docs/README.md).

- [Connecting to a board](docs/boards.md): cables, adapters, console
  rates, host tools, and how to reach each board's bootloader.
- [The OS itself](docs/os.md): architecture, boards and the device
  tree, AMP core control, porting costs, flashing mechanics.
- [Developer guide: features and API](docs/api.md): writing tasks, the
  full kernel API, the examples.
- [Loadable applications](docs/apps.md): writing, building, shipping
  and running loadable programs, and what an OS image needs to run them.
- [The built-in shell](docs/shell.md): builtins, the path tree,
  multi-core commands, driver benches.
- [Test methodology and results](docs/testing.md): the validation
  suite, the harness, measured metrics with hard bounds per target.
- [Tips and tricks](docs/tips.md): what the silicon taught us.
- [ROADMAP.md](ROADMAP.md): the forward plan, with per-board notes in
  each `bsp/<name>/README.md`.
- [Writing style](docs/writing-style.md) and
  [diagram style](docs/diagram-style.md): the rules every document and
  diagram here follows.

## Licence

ThyraOS is licensed under the **Apache License 2.0**. See
[LICENSE](LICENSE) for the full text and [NOTICE](NOTICE) for the
copyright notice.

In plain terms: you may use, modify, distribute and sell this software,
commercially or not, without paying anything. It carries an explicit
patent grant, so contributors cannot later assert patents over what
they contributed here. Two things are asked in return. Keep the
copyright and the NOTICE file with any copy you distribute, and if you
change a file, say in that file that you changed it. Nothing requires
you to publish your own changes, and nothing forces your own code to
adopt this licence.

The name "ThyraOS" is not licensed with the code. You may say your work
is based on ThyraOS; you may not name your fork ThyraOS in a way that
suggests it is this project.
