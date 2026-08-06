# Board support packages

Everything specific to one target lives in `bsp/<target>/`: its hardware
description, its bootable images, and its bring-up notes.

```
bsp/<target>/
├── README.md      bring-up notes: flashing, console, verified pin facts, quirks
├── board.dts      the hardware, as data: every fact the software may rely on
└── m7/ m4/ a7/ c906/ a55/   one image crate per core class (`cpu/` on the QEMU virts)
```

## The board is data, not code

A board contributes exactly one source file that a human writes,
`board.dts`, and no Rust at all. It is a device tree in the ordinary
format, and it is the single place where a hardware fact is allowed to
live: which pin the LED is on, where the console's registers are, how
fast the crystal runs, which memory region the second core owns.

`thyra-dtc` compiles that file at build time into two things: a set of
Rust constants that code can use without parsing anything at runtime,
and a flattened device tree blob (a DTB) that ships inside the image so
the shell can walk `/dt` and show the same tree the constants came from.
Both come from the one file, so they cannot disagree.

The reason for this shape is that hardware facts written as Rust tend to
grow behaviour. A constant becomes a function, the function grows a
special case for one board, and a year later the kernel knows what an
LED is. Data cannot do that. If you find yourself wanting to write Rust
in a BSP to describe hardware, the fact belongs in `board.dts` and the
behaviour belongs in a driver.

Each image crate is a binary: it owns the linker script, the memory
layout, the clock bring-up, and the choice of which peripheral becomes
the console. That is boot policy rather than hardware fact, and it
differs per image, which is why one board with two cores (the
STM32H745) has two image crates over one `board.dts`.

`bsp/current/` is the selection facade. An image activates its board's
feature there, `build.rs` compiles that board's `board.dts`, and every
other crate says `use board_current as board;` without knowing which
board it got.

## What is not here

Silicon-family drivers live in `drivers/src/<family>` (`stm32h7`, `xmc4`,
`imx7`, `rtd16xx`), because they serve every board using that chip
family. A BSP holds only what is true of one board.

## Adding a target

1. Write `bsp/my-board/board.dts`. Describe only what the hardware
   actually has, and cite where each fact came from in the board's
   README as you go.
2. Register the board in `bsp/current/` (an optional dependency and a
   feature) so `build.rs` can find its `board.dts`.
3. Create `bsp/my-board/<core>/` as a binary crate with a linker script,
   a `kmain`, console bring-up, and a `BootInfo`.
4. Add the crate to the workspace `members`, and add a `Platform` entry
   in `xtask/src/main.rs` giving the target triple, the console baud
   rate, and how the board is flashed or loaded.
5. Write `bsp/my-board/README.md` as you go. The flashing incantation
   and every pin fact you verified belong there rather than in your
   memory.
6. Run `cargo xtask test my-board`. A new board typically finds harness
   bugs before it finds kernel bugs, because its bootloader prompt, its
   reset behaviour, and its speed are all new; `docs/testing.md` records
   what the Milk-V Duo S found on its first run.
