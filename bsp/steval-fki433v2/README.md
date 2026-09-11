# STEVAL-FKI433V2 (on a NUCLEO-L053R8)

ST's 433 MHz S2-LP radio board, which is not a board on its own: it
plugs into a NUCLEO-L053R8 through the Arduino headers, and that
motherboard supplies the MCU, the debug probe, the console, the LED and
the button. The tree describes the pair, which is what is on the desk.

**The smallest machine in this tree, by a wide margin.** The STM32L053R8T6
has 64 KiB of flash and **8 KiB of RAM**, against 1 MiB and 176 KiB on
the FRDM-MCXN947. Two things follow, and they shape the whole image.

- The kernel is built with the `tiny` feature. Its static floor is
  8.4 kB at the usual sizes, which does not fit in 8 KiB at all: `tiny`
  scales the thread table (8 slots), the timer service's stack (1 KiB)
  and the console buffer (64 bytes).
- There is no shell and no loadable programs. The shell wants about
  40 kB of RAM, most of it one task stack, and an app block is 16 KiB.
  This image runs one task, which is what a radio node is.

Measured on the board, with one task running:

| | flash (of 64 kB) | RAM (of 8 kB) |
| --- | --- | --- |
| release | 22.4 kB | 6.7 kB, leaving 1.3 kB for the boot and interrupt stack |
| debug | 58.1 kB | the same |

Both profiles fit and clear the linker's stack-headroom assert. Most of
that RAM is one task stack: see the warning below.

## The architecture

First ARMv6-M part here, which needed a fifth architecture crate
(`os/arch/armv6m`). What differs from the Cortex-M4 and M33 ports:

- **No atomic read-modify-write.** ARMv6-M has no load-exclusive pair,
  so `fetch_add`, `swap` and `compare_exchange` do not exist. The
  kernel routes all of them through `thyra_kernel::rmw`, which masks
  interrupts here and is the instruction everywhere else.
- **No MPU**, so no stack guards: an overflow corrupts silently, as on
  ARMv7-A and riscv64.
- **One fault and no status registers.** A HardFault report names the
  thread and the faulting PC, because CFSR, MMFAR and BFAR do not exist
  on this architecture.
- **No cycle counter**, so the suite's cycle-level metrics have no
  source on this part.

## The board

| | |
| --- | --- |
| MCU | STM32L053R8T6, Cortex-M0+ at 16 MHz (HSI16, no PLL) |
| Console | USART2 on PA2/PA3 (AF4) to the ST-LINK virtual COM port, 115200 8N1 |
| LED | LD2 on PA5 |
| Button | B1 on PC13, active low |
| Radio | S2-LP, 430 to 470 MHz, on the SPI1 pins of the Arduino header |
| Probe | The Nucleo's on-board ST-LINK/V2-1 |

PA5 is both LD2 and the Arduino SCK pin, so a shield using SPI1 drives
the LED line as a clock: it flickers with bus traffic, and lighting it
deliberately fights the bus. Worth knowing before blaming a driver.

## The stack, which is the thing to watch here

**`core::fmt` is deep, and this part has no MPU to catch an overflow.**
The blink task's high-water mark is 1,108 bytes, which it reports on the
console once a minute:

```
up 60 s, blink stack 1108/2048 bytes
```

That number was learned the hard way during bring-up. At 512 bytes the
task printed one line, corrupted whatever lay below its stack, and
wandered off; at 1,024 it died in the middle of a print, truncating the
line. Neither faulted, because there is no guard to fault on. Both looked
like "the kernel hung", and the actual fault was three frames of
formatting.

So: budget about 1.2 kB for any task on this board that formats
anything, or keep formatting out of it and spend a few hundred bytes.
The minute line exists because on a board with no stack guards and no
`stacks` command, a printed high-water mark is the only warning anyone
gets.

## The radio: written, not yet run

The S2-LP's wiring is in the tree, from UM2149's pin table read through
the Nucleo-64's own header mapping in UM1724, and confirmed against the
schematic. Three things agree rather than one: the table's ground and
3V3 positions are exactly those of a Nucleo-64, and ST's driver package
uses the same three control pins for the sibling shield that shares this
pinout.

Two facts the schematic added. The daughter board's M95640 EEPROM sits
on the **same bus**, sharing SDI, SDO and SCLK with only its chip select
its own, on D8 (PA9); a 100 k pull-up holds it deselected and the driver
drives it high anyway. And the odd clock position is deliberate: CN1's
positions for SCLK and CSN are not mounted, and the board fits 0R links
on CN2 pin 4 and CN4 pin 2 instead, so SCK is D3 and CSN is A1, leaving
D13 free for the user LED.

`drivers/s2lp.rs` is generic over the HAL's `SpiBus` and holds chip
select itself, because a register access is several transfers inside one
selection. Under it, `drivers/stm32l0/spi.rs` is a master for the older
SPI IP: ST's header for this part has `CR1.DFF` and neither `CR2.DS` nor
`CR2.FRXTH`, so the frame size lives in CR1 and there is no receive
FIFO. The newer generation's setup would write reserved bits here and
leave the frame size wrong.

The image asks the part who it is. A part number of 0x03 and a version
of 0xC1 come back only if the bus, the chip select, the clock polarity
and the shutdown pin are all right at once.

**None of this has run on silicon**, and the block is the two traps
below at once: the probe is half-enumerated, so the board cannot be
flashed, and reading the radio needs the shield fitted, which is the
state in which the probe cannot reach the MCU at all. The order is
therefore: flash, fit the shield, reset.

## Bring-up, and two traps that cost time

It boots. First run on 11 September 2026:

```
ThyraOS v0.1.0
clocks: cpu 16 MHz (HSI16, no PLL), console USART2 at 115200
core 0 (cluster 0) online: armv6m / steval-fki433v2, 100 Hz preemptive
up 60 s, blink stack 1108/2048 bytes
```

The scheduler, the tick, `sleep`, the context switch, the GPIO and the
console are all proven by that: wake times came back 51 ticks apart
against 50 requested, and the minute line lands at 60 s.

**The shield must come off to debug the board.** With the
STEVAL-FKI433V2 fitted, the ST-LINK cannot reach the MCU at all:
`probe-rs` reports `JtagGetIdcodeError` and the drag-and-drop drive
leaves a `FAIL.TXT` saying the interface firmware failed to reset or
halt the target. Removing it fixes both immediately. The board sits on
the Arduino headers, which carry PA13 and PA14, and those are SWDIO and
SWCLK.

**The probe's own USB enumeration is worth checking first.** A
half-enumerated ST-LINK (debug interface present, no `NODE_L053R8`
drive, no virtual COM port) fails to open with
`kIOReturnExclusiveAccess` and looks exactly like a permissions
problem. On this host it was the cable and the port; with all three
interfaces present, everything works. `probe-rs` needs the chip spelled
`STM32L053R8`, not `STM32L053R8Tx`.

## Running it

```
cargo xtask build l053      # build only
cargo xtask run l053        # flash through the ST-LINK and open the console
```
