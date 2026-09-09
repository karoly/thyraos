# Board support packages

Everything specific to one target lives in `bsp/<target>/`: its hardware
description, its bootable images, and its bring-up notes.

```
bsp/<board>/
├── README.md        bring-up notes: flashing, console, verified pin facts, quirks
├── board.dts        what the board adds to its chip: pins, fitted parts, external memory
├── devices.rs       the board's own `/dev` entries and verbs, if it has parts of its own
└── link-<core>.ld   the board's memory split for each core's image

os/drivers/soc/<chip>.dtsi   what the silicon has, included by every board that carries it
soc/<chip>/<core>/           one image crate per chip core: boot, clocks, console, the chip's /dev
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
the shell can walk `/sys` and show the same tree the constants came from.
Both come from the one file, so they cannot disagree.

The reason for this shape is that hardware facts written as Rust tend to
grow behaviour. A constant becomes a function, the function grows a
special case for one board, and a year later the kernel knows what an
LED is. Data cannot do that. If you find yourself wanting to write Rust
in a BSP to describe hardware, the fact belongs in `board.dts` and the
behaviour belongs in a driver.

The images are the chip's, not the board's. `soc/<chip>/<core>/` is a
binary crate per chip core: the clock bring-up, the console glue over
the board's `CONSOLE` node, the peer-core plumbing, and the `/dev`
entries every board with that silicon gets (its timers, watchdog,
calendar, CRC, ADC, DMA). A board is selected as a cargo feature of
the image crate, one per board that carries the chip; the harness
passes it. The board contributes three things beside its tree: the
linker script for each core (`link-<core>.ld`, its memory split), an
optional `devices.rs` with the `/dev` entries and verbs for the parts
only it carries (compiled into the board crate as `board::devices`,
whose `register()` the image calls after its own), and the README.
Two cores on one chip are two image crates over one `board.dts`.

`bsp/current/` is the selection facade. The image's board feature
activates the board there, `build.rs` compiles that board's
`board.dts` and wraps its `devices.rs`, and every other crate says
`use board_current as board;` without knowing which board it got.

## The common dictionary

The same fact gets the same name on every board. Before exporting
anything from a `board.dts`, look here; if the concept exists, use its
name, and if it does not, add it here in the same commit that first
uses it. (This section exists because the XMC tree once exported
`ETH_MDO` while the DISCO said `ETH_MDIO`, and `_SRC` grew next to an
older `_SOURCE`.)

**Devices** (`thyra,export` on a device node; every export also
yields `<NAME>_PATH`, the node's path under `/sys`, for the driver's
registry entry to name the node it bound). A device node carries a
`label`: the chip fragment names the block ("FlexSPI0"), the board
names the part on it ("W25Q64 8 MiB QSPI flash"), and `ls /dev`
prints whichever is the outermost, so the description of a device is
tree data and not a sentence in the firmware:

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
3. If the chip is new to the tree, write its fragment
   (`os/drivers/soc/<chip>.dtsi`) and its image crate
   `soc/<chip>/<core>/` (a `kmain`, console bring-up over the board's
   `CONSOLE` node, a `BootInfo`), and add the crate to the workspace
   `members`. If the chip is already there, add your board as a
   feature of its image crates.
4. Write `bsp/my-board/link-<core>.ld` (the memory split) and, for the
   parts only your board has, `bsp/my-board/devices.rs`. Add a
   `Platform` entry in `xtask/src/main.rs` giving the image crate, the
   board, the target triple, the console baud rate, and how the board
   is flashed or loaded.
5. Write `bsp/my-board/README.md` as you go. The flashing incantation
   and every pin fact you verified belong there rather than in your
   memory.
6. Run `cargo xtask test my-board`. A new board typically finds harness
   bugs before it finds kernel bugs, because its bootloader prompt, its
   reset behaviour, and its speed are all new; `docs/testing.md` records
   what the Milk-V Duo S found on its first run.
