# NXP LPCXpresso55S69 (LPC55S69-EVK, revision A2)

Dual Cortex-M33 with TrustZone, both cores running ThyraOS as an
asymmetric pair (two kernels, one console). Third Cortex-M vendor in
the tree, the second ARMv8-M part after the Thingy:53.

- **Two kernels**: `soc/lpc55s69/core0` is the console core and
  `core1` its peer, the way the DISCO's M7 and M4 pair up; this board's
  own parts are in `bsp/lpcxpresso55s69/devices.rs`. Core 0
  prepares the shared area in SRAMX (the log ring, the boot gate, the
  published clock), points `CPBOOT` at core 1's image at flash
  0x50000 and releases it through `CPUCTRL`; core 1 writes its console
  into the ring, core 0's log pump forwards it, and the mailbox is the
  doorbell each way (IRQ0 rings core 1, IRQ1 rings core 0, NVIC line
  31 on both). `lscore` shows both cores, `ps` both thread tables,
  `prime` runs on core 1's worker, `connect` opens core 1's shell, and
  `core [start|stop|restart]` owns its lifecycle. The peer prompt
  still says `m4>`, a name the platform inherited from the DISCO.
- **Why the manual's CPUCTRL table cannot be followed**: Table 136
  reads bit 3 as "1 = clock not enabled" and bit 5 as "1 = not in
  reset"; written that way core 1's RAM stayed untouched and the core
  never ran. NXP's own multicore manager writes both bits to one
  (clock on, reset held), then clears bit 5, and sets bit 15 with the
  0xC0C4 key; done that way core 1 runs. The manual has no cross-core
  exclusive monitor either, and NXP's examples never share atomics
  between the cores, which is why this is two kernels and not SMP.
- **Flash and RAM split, and why the LPC builds in release**: the
  examples shell image with the platform is 636 KiB unoptimised, more
  than the whole flash, and 247 KiB in release (symbols kept); core 1
  with the peer services is 200 KiB of flash and 126 KiB of RAM. So
  `xtask` builds this board in release whatever the command line
  says, core 0 has the flash to 0x50000 and the first 140 KiB of the
  main SRAM (its suite image needs 138), core 1 the rest of the flash
  and the remaining 132 KiB, and SRAMX on the code bus is the shared
  area, since two kernels leave no SRAM block over. NXP's own split at
  0x72000 with SRAM2 alone was too small for core 1.

- **Console**: Flexcomm 0 as a USART on P0.30 (TX) / P0.29 (RX), both
  function 1, to the on-board LPC-Link2's virtual COM port at
  **115200 8N1**. On macOS the port is `/dev/cu.usbmodem<serial>` and
  the serial number is the probe's.
- **Flash**: `cargo xtask run lpc [--example NAME]`. The LPC-Link2 on
  this revision runs **CMSIS-DAP** firmware, so the harness's J-Link
  path is skipped and probe-rs does the work (`--chip LPC55S69JBD100`).
- **Clock**: **150 MHz on PLL0 from the 16 MHz crystal** (N 8, M 150,
  P 1, Fcco 300 MHz, NXP's own setting for this board), on revision 1B
  silicon; revision 0A would stop at FRO_HF's 96 MHz, its ceiling
  being 100 MHz. The boot ROM hands over at **48 MHz**, FRO_HF at
  96 MHz through an AHB divider of two (MAINCLKSELA 3, MAINCLKSELB 0,
  AHBCLKDIV 1, read on silicon), not the 12 MHz FRO that NXP's FRO12M
  board configuration reads as if it were the reset state: the first
  image assumed that and its tick ran four times fast, caught by
  `uptime` against a wall clock. So nothing about the clock is
  assumed: the core reads the selectors before and after it raises the
  clock, arms SysTick from what they say, and then **measures the main
  clock against the crystal with the chip's frequency meter**
  (ANACTRL FREQ_ME_CTRL, reference clk_in through INPUTMUX):
  150.002 MHz, and `uptime` against a wall clock agrees to 0.01 % over
  a minute. `cat /dev/clk` prints the selectors, the PLL and the meter's
  readings of the main clock and the FROs. Flash runs at FLASHTIM 11
  with prefetch on, which took the context switch from 64 to 56 us; the
  core voltage is the default 1.05 V, the lowest value of the manual's
  band for 131 to 150 MHz, and the kernel's 72-test suite passes on it.
  The console is unaffected by any of this: Flexcomm 0 is clocked from
  the 12 MHz FRO directly (FCCLKSEL0 = 2).
- **Two bugs the suite found here and nowhere else**, both in the
  ARMv8-M stack guard (`MSPLIM`) and both fixed in the arch crate: the
  fault shims moved MSP onto the handler stack with the dead thread's
  limit still armed, and on this board that stack links below every
  thread stack, so the handler's first push overflowed again and the
  core locked up silently (test 018); and a faulted thread that is
  switched away before it reaches the exit path came back with its old
  limit armed above its new stack pointer, with the same result. Test
  102 also learned that this NVIC has 64 lines, not the 100-plus the
  test assumed a spare line from.
- **Facts, and where they are from**: every address, bit and pin is
  from `LPC55S69_cm33_core0.h` and the LPCXpresso55S69 board files in
  NXP's MCUXpresso SDK. Verified on silicon so far: the console both
  ways, the boot-time clock decode, the 100 Hz tick against a wall
  clock, `reboot` (a plain SYSRESETREQ comes back through the ROM),
  flashing with probe-rs, the RGB LED (`led 0 on` lights red, so the
  LEDs are active-low as board.h's `LOGIC_LED_ON 0` says), all three
  buttons through their on-chip pull-ups (SW3 reads pressed while
  held, SW1 and SW2 released), the platform shell (`ls /dev`,
  `/sys`) in the `--example shell` image, the validation suite,
  72 of 72 at 150 MHz (`cargo xtask test lpc`; in release with core 1
  alive the context switch measures 10.2 us, interrupt latency 1.1 us
  worst and the critical section 0.9 us), and the first `/dev`
  peripherals: `timer0` (CTIMER0 counting microseconds from the main
  clock, within a percent of the tick), `rtc0` (the seconds counter on
  the 32.768 kHz crystal, measured at 32760 Hz by the frequency
  meter; `date` sets it and it kept its count across `reboot` and
  across a watchdog reset) and `wdt0` (`wdg bite` reset the board
  after two seconds and the cause read "watchdog" from `AOREG1`).
  Pin interrupts work too: `pinttest` points a PINT channel at the red
  LED's pad, toggles it and counts six edges of six, then parks a task
  on the channel and wakes it with one more edge; `button <id> wait`
  parks the shell on the same path until a real press (the buttons
  take PINT channels on first use, falling edge, since they are
  active-low). A channel's semaphore counts every edge, so waiting
  consumes stale counts until the edge counter moves, which is what
  makes "the next press" mean the next one.
- **Hardware PWM**: the red LED's pad P1.6 is CTIMER2's match output
  1 on pin function 3, so `pwm <percent>` and the `hal-demo` image's
  `breathe` task drive it from the timer, with match 3 as the period
  and the duty through the match shadow register so a change lands at
  a period boundary. The output is low from the counter's reset until
  the match, which for an active-low LED makes the match value the
  on-time directly. `cat /dev/pwm0` reads the registers and samples
  the pad: at 2.5 kHz the measured duty tracks the fade and the
  longest dark stretch is one period. Confirmed by eye (2026-09-08):
  a smooth fade with no flashes at the dark end, while the kernel idles
  in WFI, so unlike the XMC's CCU this timer keeps its clock in sleep,
  as UM11126 13.3.3 says. The demo's `button` task toggles the green
  LED once per press of SW3, parked on PINT in between; confirmed by
  hand the same day.
- **I2C**: Flexcomm 4 as a master at about 95 kHz from the 12 MHz FRO
  on P1.20 (SCL) and P1.21 (SDA), function 5 with pull-ups as NXP's
  pin table has them; the driver is the manual's MSTPENDING and
  MSTSTATE state machine with a repeated start for register reads.
  `i2cscan` (and `cat /dev/i2c4`) find the WM8904 codec at 0x1A and
  the accelerometer at 0x1D; `cat /dev/accel0` reads its WHO_AM_I as
  0x4A, an MMA8652, and its three axes: 1.01 g on Z with the board
  flat on the desk.
- **The small blocks**, each read by `cat` and each verified: `crc0`
  reproduces the cross-board CRC-32/MPEG-2 vector 0x24964540 (the
  engine's own CRC-32 mode is the reflected IEEE one, so the words go
  in high byte first with reversal and complement off; the `crc` verb
  checks the IEEE mode against software too). `hash0` gives the
  standard's SHA-256 of "abc" with the CPU feeding blocks through
  INDATA and `HASHSWPB` set; `sha256 <text>` hashes a string. `rng0`
  runs the manual's online chi-squared test and gives words at about
  625 us each, 50 % of bits set over 256 words; the trap is
  `COUNTER_CFG.MODE`, which must be 2 (free running) or the refresh
  counter never moves, and which NXP's driver preserves from the ROM
  rather than setting. `adc0` calibrates (offset then gain, NXP's
  sequence) and reads VDDA as 3.298 V and the bandgap as 1.032 V at
  16 bits; `adc <n>` reads a channel (0 is P0.23). `temp0` reads the
  die at 31 degrees through channel 26 and the revision 1B formula.
- **DMA**: DMA0 with its 23-entry descriptor table in RAM on a 512-byte
  boundary; `dmatest` copies 4 KiB of the image's flash into RAM on
  channel 0 by software trigger in 125 us and the CPU finds every word
  equal. The descriptors hold end addresses (the last item, not one
  past it) and the count minus one, at most 1024 per descriptor.
- **SPI**: the high-speed SPI (Flexcomm 8) on the pins NXP's own SPI
  example uses here, SCK P1.2, MOSI P0.26, MISO P1.3, with SSEL1's
  pin P1.1 driven as a GPIO chip select the way the shared NOR layer
  expects; the hardware selects stay deasserted. `spitest` proves the
  bus without anything attached: a PINT channel on the clock pad
  counts 128 rising edges for 16 bytes, with the bus at 2 kHz because
  eight 12 MHz clocks fit inside one interrupt's latency and count as
  one. `/dev/flash0` probes for a JEDEC id at 12 MHz and reports that
  nothing answers, which is true of this board on its own; a NOR on
  the header would make it a block and flash device like the XMC's.
- **The microSD slot**: the SD/MMC host driven by the CPU through its
  FIFO, the shared card layer on top. `cat /dev/sd0` identifies the
  card in the slot (a 16 GB card, 31116288 blocks); `mount sd0` mounts
  its exFAT volume and `ls`, `cat` and `fsum` read it. The trap was
  the clock phase: at the 24 MHz data clock every block failed its
  CRC while 12 MHz was clean, and the cure is the sample and drive
  delays NXP's driver programs into SYSCON's SDIOCLKCTRL at every
  speed (3 ns and 7.75 ns), which the manual's programming sequence
  never mentions. The card clock is the 96 MHz FRO through SYSCON's
  divider with the host's own divider bypassed, as 22.8.2.3 asks. The
  device registry's ceiling went from 16 to 24 for this board's
  seventeen entries. probe-rs's separate `reset` step afterwards
  reports `Dap(FaultResponse)` and can be ignored: the download's own
  reset has already restarted the board by then.
- **Two things seen before the first image was even built**:
  - The resident NXP firmware is a TrustZone-secure build (initial
    stack pointer 0x3000_8000, reset vector 0x1000_0145: both secure
    aliases), and with it in place the debug port answers FAULT to any
    non-secure-attributed memory access. probe-rs reads the secure
    aliases (0x1... flash, 0x3... RAM) fine and the SCS fine. Plain SDK
    images link at 0x0 and boot on this kit, so ours does too.
  - The boot ROM reads vector-table words 8, 9, 10 and 13 as the image
    header and boots a plain image only if the type word (offset 0x24)
    is zero. The arch crate now emits zeros in those reserved slots,
    where it used to place its "unhandled" reporter.

What comes next, phase by phase and with the manual sections behind
each claim, is in [ROADMAP.md](ROADMAP.md).
