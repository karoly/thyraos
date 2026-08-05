# ThyraOS

A real-time operating system written from scratch in Rust: no external
dependencies, not even in the proc macros. One portable kernel core
runs on four architectures (ARMv7E-M, ARMv7-A, ARMv8-A, RISC-V), and
every feature is proven on silicon through a shell command and a
66-case validation suite before it counts as done.

| target | arch | status |
| --- | --- | --- |
| QEMU `virt` ×2 | aarch64, riscv64 | all features; regression targets in the automated suite matrix |
| STM32H745I-DISCO | ARMv7E-M (M7+M4) | primary target: 400 MHz dual-core AMP, full driver wave, FAT filesystem on eMMC, loadable apps, suite green |
| XMC4700 Relax Kit | ARMv7E-M (M4) | second MCU vendor: 144 MHz PLL, driver bench, microSD (read-only), clock self-measured against its 32 kHz crystal, suite green |
| PICO-PI-IMX7 (i.MX7D) | ARMv7-A (2×A7 + M4) | first A-profile port: U-Boot chainload, caches + PMU measurement, suite 66/66 at 4 µs context switch; the M4 runs its own kernel instance from DDR under A7 lifecycle control (240 MHz, measured) |
| Milk-V Duo S | RISC-V (T-Head C906) | first RISC-V silicon: boots to the shell over UART0; not yet in the automated matrix |
| XpressReal T3 (RTD1619B, 4×A55) | ARMv8-A | EL2 boot with own MMU, GICv3, drivers, MMU stack guards, and **SMP**: one kernel scheduling all four cores; suite 66/66 |

Highlights: preemptive fixed-priority scheduling with priority
inheritance; AMP with typed cross-core channels, a boot gate, remote
spawn and kill; loadable applications behind a versioned ABI
table (programs on disk are shell commands); a from-scratch FAT16/32
reader; MPU stack guards with per-thread fault recovery; and a
certification-style validation suite with hard timing fences, run on
the whole board matrix by one command.

## Quick start

Rust via rustup (targets auto-install) and QEMU.

```sh
cargo xtask run aarch64 --example shell   # boot in QEMU (ctrl-a x quits)
cargo xtask run disco                     # build BOTH H745 images, flash, tail
cargo xtask run xmc --example shell       # XMC4700 over J-Link
cargo xtask run pico --example suite      # i.MX7: chainload via U-Boot Y-modem
cargo xtask test all                      # the validation matrix, one command
```

Your application lives in `application/` (ships as a hello template);
`--example NAME` swaps in a demo. Consoles: DISCO 460800, XMC and pico
115200.

## Layout

`kernel/` portable core · `arch/*` boot/vectors/switch per ISA ·
`hal/` traits + device-tree vocabulary · `bsp/<board>/` board.dts + image
crates (`bsp/current` compiles the selected tree) · `drivers/` vendor driver families · `fs/` `fdt/` `dtc/`
filesystem and device-tree tooling · `examples/` demo suite +
validation suite · `api/` the application ABI · `xtask/` build/flash/
test automation.

## Documentation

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
- [ROADMAP.md](ROADMAP.md): the forward plan; per-board notes in each
  `bsp/<name>/README.md`.
