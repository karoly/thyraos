# Muselab iCESugar Pro (Lattice ECP5 LFE5U-25F)

The first board where the silicon is ours too: the "chip" is a LiteX
SoC, the ThyraOS SoC, built from `lattice/soc/icesugar_soc.py` beside
this repository. One VexRiscv RV32IMAC core in machine mode, so this is
the first target of `arch/riscv32`.

There is **no BIOS and no boot ROM**. The core resets straight into the
memory-mapped SPI flash at the start of this image; `arch/riscv32`'s
`boot.s` calls the SoC's `_thyra_early` (`soc/thyrasoc-ecp5/cpu/src/early.s`)
to bring the SDRAM up from a stack in the 8 KiB SRAM, copies the rest of
the image into the SDRAM and enters the kernel there. The flash is
1x SPI and slow, so only that boot path runs from it.

## Facts

| what | value | source |
| --- | --- | --- |
| FPGA | LFE5U-25F, CABGA256, ~24k LUTs | JTAG idcode `0x41111043` |
| core | VexRiscv IMAC, M-mode, no FPU, no MMU; 8 KiB I and D caches, dynamic branch prediction | regenerated, `lattice/soc/cpu/Makefile` |
| system clock | 50 MHz | gateware; timing closes at 50.7 MHz (nextpnr seed 1) |
| CLINT | `0xf001_0000`, mtime = sys_clk | `lattice/soc/clint.py` |
| interrupts | LiteX VexRiscv controller, CSR `0xBC0` mask / `0xFC0` pending | LiteX `irq.h` |
| UART (console) | `0xf000_3000`, line 0, 115200 fixed in gateware | `csr.csv` |
| SDRAM | 32 MiB IS42S16160 at `0x4000_0000`, 16-bit SDR, CL2 | LiteX BIOS memtest passed on this board |
| framebuffer | `0x41f0_0000`, 640x480 RGB565, GPDI (HDMI) | gateware; scanout not yet seen on a monitor |
| SRAM | 8 KiB at `0x1000_0000` | gateware |
| SPI flash | W25Q256, mapped at `0x2000_0000`; bitstream at 0, image at 1 MiB | gateware |
| reset | `ctrl_reset` at `0xf000_0800` resets the SoC into flash | LiteX `SoCController` |
| blitter | `0xf000_0000`, line 1: fill/copy of 16-bit pixels, 90 MB/s fill | `lattice/soc/blitter.py`; `gpu test` passes |
| caches | L1 D write-through, 8 KiB write-back L2 on the CPU's path | the blitter and scanout see neither |
| uncached SDRAM | `0x9000_0000`, the same 32 MiB past every cache | how the CPU reaches pixels (`DRAM_UNCACHED_OFFSET`) |
| staging SRAM | 16 KiB at `0x1100_0000` | where the CPU draws for the blitter to upload |

The addresses come from the gateware build's `csr.csv`. LiteX hands out
CSR blocks in declaration order, so a peripheral added to the SoC can
move the others: check the chip fragment
(`os/drivers/soc/thyrasoc-ecp5.dtsi`) against `csr.csv` after every
gateware change.

The LiteX UART's receive FIFO pops when the rx event is cleared, not
when `rxtx` is read: see `drivers/src/litex_uart.rs`.

## Hardware setup

One USB cable to the iCELink (the DAPLink on the carrier). It is the
JTAG probe (CMSIS-DAP, `1d50:602b`), the console (`/dev/cu.usbmodem*`,
115200 8N1) and a drag-and-drop drive at once.

**Open the console after a JTAG operation, not before.** A port that is
open across a load or a flash write reads nothing afterwards; reopening
it fixes that.

## Loading

The gateware goes to the bottom of the flash once (`make flash` in
`lattice/soc`); after that only the image changes:

```sh
cargo xtask run icesugar     # build, write to flash at 1 MiB, tail the console
cargo xtask test icesugar    # same, with the suite image; parses the verdict
```

openFPGALoader writes the flash through a JTAG-to-SPI bridge bitstream,
then reconfigures the FPGA from flash, so every write ends in a clean
boot of the new image. Power-on boots it too.

No loadable programs yet: the loader relocates for arm, aarch64 and
riscv64 only.

## The display path

`gpu` in the shell drives it (`soc/thyrasoc-ecp5/cpu/src/gpu.rs`):

| command | does |
| --- | --- |
| `gpu on` / `gpu off` | start or stop the HDMI scanout |
| `gpu test` | the blitter self-test, in scratch DRAM behind the visible frame; needs no monitor |
| `gpu bench` | blitter fill and scroll against a CPU fill |
| `gpu demo` | colour bars, a grey ramp and text, drawn through the GUI library |
| `gpu fill x y w h c` | fill a rectangle (colour RGB565, `0x` for hex) |
| `gpu copy sx sy dx dy w h` | copy one; overlap is fine |

The CPU reaches pixels only through the uncached alias, never through
the L2: the blitter and the scanout read and write the SDRAM through
their own controller ports, and a pixel parked in the write-back L2
would be invisible to them. The blitter accepts alias addresses as
they are.

A CPU store off the core costs about 7 cycles wherever it goes (the L1
writes through, with no write buffer), so drawing code writes pixels
once, into the staging SRAM, and lets the blitter move and scale them.
