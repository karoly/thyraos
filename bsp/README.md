# Board support packages

Everything specific to one target lives in `bsp/<target>/`: its hardware
description, its bootable image(s), and its bring-up notes.

```
bsp/<target>/
├── README.md      bring-up notes: flashing, console, verified pin facts, quirks
├── board/         library: the device tree (const nodes) + owned devices
├── platform/      binary: linker script, clocks, console glue, BootInfo
└── m7/ m4/ a7/ c906/ a55/   one image crate per core class (`cpu/` on the QEMU virts)
```

**Why two crates per target.** `board/` is *hardware fact as data* — an
LED's pin, the console's node, a shared-memory region — consumed by
applications and examples (`use board_current as board;`). `platform/` is
*this image's boot policy* — memory layout, clock bring-up, which
peripheral becomes the console. A linker script belongs to a package, so
one board with two cores (STM32H745) needs two platform crates around one
board crate; conversely two boards with the same silicon can share a
platform crate.

**What is NOT here.** Silicon-family drivers live in `drivers/src/<family>`
(e.g. `stm32h7`, `xmc4`) — they serve every board using that chip family.
BSP holds only what is true of *this board*.

`current/` is the selection facade: platforms activate their board's
feature on it, and everything else says `board_current`.

## Adding a target

1. `bsp/my-board/board/` — device-tree consts + `take_*` singletons.
   Follow the contract documented in `bsp/current/src/lib.rs`; provide
   only what the hardware has.
2. Register it in `bsp/current/` (optional dependency + feature).
3. `bsp/my-board/platform/` — linker script, `kmain`, console bring-up,
   `BootInfo`. Point its `board-current` dependency at your feature.
4. Add both crates to the workspace `members`, and a `Platform` entry in
   `xtask/src/main.rs` (target triple + how to flash it).
5. Write `bsp/my-board/README.md` as you go — the flashing incantation
   and every pin fact you verified belong there, not in your memory.
