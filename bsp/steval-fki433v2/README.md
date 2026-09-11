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

Measured, release build: 22.1 kB of flash and 5.3 kB of RAM, leaving
about 2.9 kB for the boot and interrupt stack. The debug build is
57.2 kB of flash and the same RAM, so both profiles fit and the
linker's stack-headroom assert holds.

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

## What is not here yet

**The radio.** The S2-LP's own wiring (chip select, SDN, and which GPIO
carries its interrupt) is in UM2149's pin table, which has not been read
off a source this repository can cite. The tree describes the
motherboard and says so rather than guessing; the radio node goes in
when that table is in hand.

**A verified boot.** This has never run on the hardware. It builds,
links and fits, and the numbers above are real, but every claim about
what the board does at run time is still a claim. Bring-up needs the
ST-LINK to be openable, which on this host it is not: `probe-rs` and
`st-info` both fail to claim it (`kIOReturnExclusiveAccess`) while an
NXP MCU-Link on the same machine works, which points at the USB
accessory permission rather than at the board.

## Running it

```
cargo xtask build l053      # build only
cargo xtask run l053        # flash through the ST-LINK and open the console
```
