# Board support packages

Everything specific to one target lives in `bsp/<target>/`: its hardware
description, its bootable images, and its bring-up notes.

```
bsp/<target>/
├── README.md      bring-up notes: flashing, console, verified pin facts, quirks
├── board.dts      what the board adds to its chip: pins, fitted parts, external memory
└── m7/ m4/ a7/ c906/ a55/   one image crate per core class (`cpu/` on the QEMU virts)

os/drivers/soc/<chip>.dtsi   what the silicon has, included by every board that carries it
```

## The board is data, not code

A board contributes exactly one source file that a human writes,
`board.dts`, and no Rust at all. It is a device tree in the ordinary
format, and it is the single place where a hardware fact is allowed to
live: which pin the LED is on, where the console's registers are, how
fast the crystal runs, which memory region the second core owns.

The facts split in two layers. What the silicon has, the cores, the
internal memories and their traps, the peripheral blocks with their
addresses and interrupt lines, and the tree's default split of the
chip between kernels, is written once as a chip fragment next to the
drivers that speak to it, `os/drivers/soc/<chip>.dtsi`. The board's
tree includes that fragment and adds what the board did: the pins it
chose, the parts it soldered on (the console role, a sensor, a flash),
the external memory, and the layout of that memory. A board may name
a chip node again to add to it or to narrow a default; a board never
invents silicon. So a second board on a chip already in the tree is a
short file of pins and parts.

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

## The common dictionary

The same fact gets the same name on every board. Before exporting
anything from a `board.dts`, look here; if the concept exists, use its
name, and if it does not, add it here in the same commit that first
uses it. (This section exists because the XMC tree once exported
`ETH_MDO` while the DISCO said `ETH_MDIO`, and `_SRC` grew next to an
older `_SOURCE`.)

**Devices** (`thyra,export` on a device node):

| name | meaning |
| --- | --- |
| `CONSOLE` | the UART (or equivalent) the kernel console uses |
| `ETH` | the ethernet MAC |
| `QSPI` | the serial-NOR flash's SPI/QSPI controller |
| `GICD` / `GICC` / `GICR` | interrupt controller blocks (GICv2 has C, GICv3 has R) |
| `PLIC` / `CLINT` | the RISC-V equivalents |

Other device exports use the chip's block name (`RNG`, `LTDC`, `FMC`,
`RADIO`, `SAADC`, ...): there is no invented vocabulary for blocks
that exist on one family only.

**Memory regions** (`thyra,region` exports and memory-map labels):

- Memory-map labels use the vendor's own name for the block
  (`DSRAM1`, `OCRAM`, `DRAM0`, `PSRAM1`); `FLASH` is the boot flash.
- `<BLOCK>_SRAM` is a carve-out dedicated to one peripheral's DMA
  (`ETH_SRAM` on the DISCO and the XMC).
- `SHARED_SRAM` is the cross-core shared window (`SHARED_SRAM_M4`
  where a second core sees it at a different address).
- Offsets *within* an exported region end in `_OFF`
  (`LOG_RING_OFF`, `APP_IPC_OFF`, `BATT_MAILBOX_OFF`, `CORE_GATE_OFF`).
- Absolute addresses end in `_ADDR`
  (`LOAD_ADDR`, `M4_IMAGE_ADDR`, `NET_IMAGE_ADDR`, `M4_LOG_RING_ADDR`).

**Clocks** end in `_HZ`: `TIMEBASE_HZ` (the architectural counter),
`CPU_HZ`, `PERIPH_HZ` (a boot/peripheral clock where that is the
useful fact), `APB1_HZ`-style bus clocks.

**Pins**:

- A single pin export is `<BLOCK>_<SIGNAL>` with the *neutral* signal
  role, not the vendor's dialect: `ETH_MDIO` even where the datasheet
  says MDO; `CONSOLE_TX`/`CONSOLE_RX`.
- Pin groups are `<BLOCK>[_<ROLE>]_PINS` (`SD_PINS`, `LTDC_PINS`,
  `ETH_MII_PINS`, `ETH_TX_PINS`/`ETH_RX_PINS` where the two
  directions are configured differently).
- Chip-level input-mux selects are `<BLOCK>_<SIGNAL>_SOURCE`
  (`CONSOLE_DX0_SOURCE`, `ETH_CRS_DV_SOURCE`).

**Device facts** hang off their block: `ETH_PHY_ADDR`,
`DAC1_OUT1_ADC1_CH`. LEDs and buttons are named by silkscreen label
(`LED1`, `BUTTON2`), never by colour or position.

**Deployment policy** a board declares about a device also lives in
its node: `thyra,read-only;` (the standard devicetree `read-only`
idea) generates `<EXPORT>_READ_ONLY`, which the device registration
honors: the XMC's microSD refuses writes because its tree says so,
and lifting that is a board.dts edit, not a code change.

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
