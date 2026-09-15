# NXP FRDM-MCXN947 (MCXN947VDF)

Dual Cortex-M33 with TrustZone, a kernel on each core: core 0 is the
console core and core 1 its peer. Fourth Cortex-M vendor family in the tree and the
third ARMv8-M part, after the Thingy:53 and the LPCXpresso55S69, whose
port this one follows closely: the MCX N is an LPC55 that went to a
Kinetis school (LPC-style SYSCON gates and Flexcomm clock muxes, but
an SCG for the main clock, per-port PCR pin muxing, Kinetis GPIO, and
an LPUART inside each LP_FLEXCOMM).

- **Console**: LP_FLEXCOMM 4 as an LPUART on P1.8 (TX) / P1.9 (RX),
  both function 2, to the on-board MCU-Link's virtual COM port at
  **115200 8N1**, clocked from the 12 MHz FRO (OSR 25, SBR 4, 0.16 %
  off). On macOS the port is `/dev/cu.usbmodem<serial>` and the serial
  number is the probe's.
- **Flash**: `cargo xtask run mcxn [--example NAME]`. The MCU-Link
  runs **CMSIS-DAP** firmware, so the harness's J-Link path is skipped
  and probe-rs does the work (`--chip MCXN947`). The boot ROM accepts a
  plain image with vector-table words 8, 9, 10 and 13 zero, as the LPC
  does, and the arch crate emits zeros there.
- **The SWD speed trap**: once the core runs at 150 MHz with the
  regulators at over-drive, probe-rs at the probe's default SWD clock
  answers with access-port FAULTs. A download then fails (and the old
  image keeps running, so symbol addresses lie), and a reset that
  errors leaves the board booting **silent**: the banner never
  arrives while typed input is still acted on and a byte written into
  the LPUART's data register through the probe still comes out. It
  looked like a dead transmitter for an evening. MEASURED: 200 kHz and
  500 kHz clean on every try, 1 MHz one boot in three broken, 2 and
  4 MHz clean in small samples, and a later run saw one 500 kHz reset
  fail. The harness downloads at 500 kHz, resets at 200 kHz and
  retries a failed reset; by hand, pass `--speed 200` to every
  probe-rs command, and run `probe-rs verify` whenever the board and
  the symbols disagree.
- **Clock**: the ROM hands core 0 over on the **12 MHz FRO** (SCG
  `CSR.SCS` 2, `AHBCLKDIV` 0, read on silicon before the first image
  ran) with FRO_HF already running at 48 MHz. The platform runs
  **150 MHz on PLL0** from FRO_HF (48 MHz over N 8, times M 50, over
  2P with P 1, NXP's `BOARD_BootClockPLL150M`), through the SPC's
  over-drive levels for the core LDO and the DC-DC (`ACTIVE_CFG` level
  code 2, 1.2 V per the datasheet) and the SRAM at its matching
  voltage, with three flash wait states; the order is NXP's: main
  clock to FRO12M, voltages, wait states, FRO_HF, the PLL with its
  latch bits and lock wait, then the switch. FRO_HF at 48 MHz at the
  reset voltages is the fallback. The 24 MHz crystal is started (SOSC
  range 1) and the **frequency meter** measures the core against it:
  150.6 MHz, because FRO_HF is 48.2 MHz on this unit and the PLL
  multiplies the error, so the tick is armed from the measurement and
  `uptime` keeps wall-clock time. The meter's sources only tick once
  SYSCON `CLOCK_CTRL` routes them (bits 1, 3 and 4, NXP's meter
  example); without that the reference never counts. `cat /dev/clk`
  prints the selectors, the PLL, the regulator levels and the meter's
  readings of the core, FRO_HF, FRO12M and the 32 kHz oscillator. A
  probe-rs reset is a core reset only: the SCG, the SPC, the UART and
  RAM contents all survive it, so the boot line reports whatever the
  previous image selected.
- **The SRAM trap**: RAMA, the first 32 KiB at 0x2000_0000, and SRAMX
  at 0x0400_0000 are the ECC-protected blocks, and the ROM leaves
  their controllers' **automatic clock gating on** (`SYSCON
  AUTOCLKGATEOVERRIDEC` 0 while `AUTOCLKGATEOVERRIDE` is 0xFFFF for
  RAMB to RAMH; `ECC_ENABLE_CTRL` 3). In that state a **byte store to
  a RAMA word is lost** whenever the running thread's stack is also in
  RAMA (MEASURED: every iteration of a store-store-read probe fails on
  a RAMA stack and none on any other stack; word stores are fine), and
  a byte store to SRAMX hung the core. The kernel met it as the suite
  stalling after its first test with a thread Ready in the table but
  absent from the ready mask: the scheduler's `state` and `on_core`
  bytes share a word, and the helper's stack was in RAMA. The platform
  sets bits 31 and 30 of `AUTOCLKGATEOVERRIDEC` before anything else
  runs (`syscon::sram_gating_off`), after which the same probe is
  clean on both blocks and the suite passes with the kernel linked
  from 0x2000_0000. NXP's errata sheet (MCXNx4x_0P02G, ERR051379)
  names this gating-plus-ECC combination for misaligned reads; the
  lost byte writes are not in it. Linking above RAMA was the
  experiment that isolated the block.
- **Timebase, watchdog, calendar** (phase 2): CTIMER0 counts FRO12M
  through a prescaler of 12 for `/dev/timer0`, 1.0006 MHz against a
  wall clock over 34 s (the tick 100.02 Hz over the same window). The
  windowed watchdog on the 1 MHz clock (`CLOCK_CTRL.FRO1MHZ_CLK_ENA`
  and `WDT0CLKDIV` un-halted) resets the board from `wdg bite`, and
  `/dev/wdt0` names the cause from the CMC's sticky `SSRS` (watchdog
  0x2010, `reboot` 0x4010, MEASURED). The calendar is the Kinetis
  IRTC in the VBAT domain: date fields, the year as an offset from
  2112, unlocked by four byte writes to `STATUS`, clocked by the
  board's 32.768 kHz crystal once `VBAT STATUSA.OSC_RDY` says it runs
  (32707 Hz on the meter at scale 20). It keeps time across `reboot`
  and across the watchdog's reset; the "set since power-on" mark
  lives in the unused alarm's year register, whose middle bits do not
  exist, so the signature avoids them.
- **The VBAT twin-register trap**: every VBAT control register
  (`FROCTLA`, `OSCCTLA`) has a B twin (`FROCTLB`, `OSCCTLB`) that must
  hold its bitwise inverse before the setting takes. Skipping the twin
  left the RTC without its 16 kHz clock, and the first RTC register
  access **hung the AHB bus**, core and debug port both: the kernel
  never came up and the MCU-Link answered every command with a USB
  timeout, replug or not, because the board booted the same image
  again. **Recovery**: unplug the USB, hold ISP (SW3), plug in, wait
  two seconds, release; the ROM sits in ISP mode with an idle bus and
  probe-rs can flash over SWD again.
- **The temperature sensor** (phase 5): the P3T1755 hangs on I3C1
  (SCL P1.17, SDA P1.16, the block's pull-up line P1.11, all function
  10) and answers I2C address 0x48 before any dynamic address is
  handed out, so `/dev/temp` reads it through the I3C controller's
  legacy I2C mode at 400 kHz, FRO_HF over two as the functional clock
  and NXP's baud arithmetic repeated integer for integer: 26.5 C at
  the bench, moving with a finger on the part (MEASURED). `i3cscan`
  finds it alone on the bus. I3C SDR and dynamic addressing wait for
  a second device.
- **CRC and ADC** (phase 7, the bare-board part): the Kinetis CRC
  engine gives the textbook CRC-32 of "123456789" and the cross-board
  CRC-32/MPEG-2 vector (MEASURED, first try); `/dev/crc` checks both.
  The 16-bit LPADC calibrates (offset and gain, NXP's sequence) from
  FRO_HF over two, referenced to the VREFH pin at 3.3 V; `adc
  <channel>` reads a channel and `/dev/adc0` the die temperature from
  channel 26 with NXP's constants for this part: 28.7 C against the
  board sensor's 26.4 C. Two traps: the first two conversions of the
  sensor pair are unsettled and are discarded, as on the LPC; and the
  VREF block's output as the reference (code 1, what NXP's
  temperature example selects) gave a wandering, wrong pair here, so
  the reference is the pin until the block is brought up properly.
  DAC, comparators and op-amps wait for a wire on the header.
- **DMA** (phase 8): DMA0 is a sixteen-channel eDMA (the Kinetis
  one, a 4 KiB page per channel holding its transfer control
  descriptor). `dmatest` copies 4 KiB of the image's own flash into a
  RAM buffer through channel 0 as one major iteration and compares:
  97 us, every word matching (MEASURED). The buffer is at
  0x20002000, inside RAMA, so the ECC block takes DMA writes once its gating is off.
  Peripheral requests through `CH_MUX` wait for a peripheral that
  wants them.
- **The QSPI flash** (phase 9): the W25Q64 on FlexSPI0 port A1 (SS0
  P3.0, SCLK P3.7, DQS P3.6, D0 to D3 P3.8 to P3.11, all function 8)
  through the controller's IP command path, never the memory-mapped
  one, so the cache stays out of the picture: a lookup table with
  quad I/O read, single-line read, status reads, write enable, sector
  erase and page program, clocked from FRO_HF over two, sampling on
  the looped-back clock (`RXCLKSRC` 1, as NXP's example). The part
  reports JEDEC ef 40 17 with quad enable already set in its
  non-volatile status (MEASURED). `/dev/flash0` offers both views: 4 KiB
  erase sectors for littlefs and 512-byte blocks for FAT, the block
  writes taking the SPI NOR layer's three speeds (identical data, bits
  that only clear, and the full sector read-erase-program through a
  static scratch sector). littlefs formatted, mounted, populated with
  both demo apps, `hello` run from it, and mounted again after `reboot`
  with the same checksum; FAT16 formatted and rewritten in place
  (MEASURED). A sector erase is 56 ms, a page program 1 ms.
  `qspitest` exercises the last sector without a filesystem.
- **`probe-rs download` does not restart the core**: without
  `--reset` the chip sits wherever the flash loader stopped, with the
  peripherals in their ROM state and a HardFault marked active, which
  looks exactly like an early boot crash. The harness passes
  `--reset` and issues no separate reset on this board.
- **Two kernels** (phase 14): `soc/mcxn947/core0` is the console
  core and `core1` its peer (this board's own parts, the sensor, the
  QSPI flash and the LED's PWM, are in `bsp/frdm-mcxn947/devices.rs`),
  the LPC55S69's pattern register for register: core 0 prepares the shared area in SRAMX (the log ring,
  the boot gate, the published clock), points `CPBOOT` at core 1's
  image and releases it through `CPUCTRL` (bit 3 set is the clock on,
  bit 5 set is the reset held, the 0xC0C4 key and bit 15 in every
  write, as NXP's multicore manager does it; the ROM hands over with
  0x28); core 1 writes its console into the ring, core 0's log pump
  forwards it, and the mailbox is the doorbell each way (`MBOXIRQ[1]`
  rings core 1, `MBOXIRQ[0]` rings core 0, NVIC line 54 on both).
  `lscore` shows both cores answering, `ps` both thread tables,
  `prime` runs on core 1's worker, `connect` opens core 1's shell, and
  `core [start|stop|restart]` owns its lifecycle (MEASURED, all of
  them). Core 1 is built soft-float without the DSP extension, as NXP
  builds it. Its image lives in the **second 1 MiB flash block**,
  where probe-rs puts it from the ELF before core 0's image goes in:
  unoptimised it is 520 KiB, twice what NXP's split at 0xC0000 leaves,
  and this board builds in debug like the single-kernel ones.
- **The RAMH trap**: the main SRAM's last block, RAMH at 0x2006_0000
  (32 KiB), **bus-faults on this unit**: on core 0, on core 1 (whose
  first push onto a stack at 0x2006_8000 reset the whole part, CMC
  `SSRS` bit 16, "CPU1 system reset", a reboot loop that looked like a
  broken release sequence for an hour) and on the debug port, in the
  ROM's hand-over state before any clock or regulator code runs
  (MEASURED 2026-09-09). The same probe read the block on 2026-09-08,
  before the ROM's ISP mode had been used on the board; the block
  clocks (`AHBCLKCTRL0` bits 2 to 8), the gating overrides, the ECC
  control, the CMC's SRAM disable and retention, the SPC's SRAM
  voltage and the AHBSC rules all read as for the working blocks. Bet:
  the ISP ROM leaves the block locked until a power cycle. Until that
  is known, no image keeps anything there: core 0 has the first
  224 KiB of SRAM (its suite image needs 130), core 1 the 160 KiB
  above that, and the tree lists RAMH as its own region. A release
  sequence that "does nothing" is diagnosed the way it was found: a
  spin loop poked into RAM, `CPBOOT` at it, then a push added.
- **Board devices**: the RGB LED's three dies (RED P0.10, GREEN P0.27,
  BLUE P1.2, active low) through `led`, the two user buttons (SW2
  P0.23, SW3 P0.6, active low, on-chip pull-ups) through `button`.
- **Button interrupts** (phase 3): a button's edge wait parks on the
  GPIO port interrupt (`ICR[pin]` with the Kinetis IRQC codes, output
  0 on NVIC line 17 + 2 times the port), eight slots with a semaphore
  and an edge counter each; `edgetest` proves the path without a
  finger, counting the PWM pad's edges through the interrupt: 499 in a
  second at a 500 Hz carrier, and a wait that returns on the next
  edge (MEASURED).
- **PWM** (phase 4): CTIMER0's match 0 is the red LED's pad on
  function 4, driven from FRO_HF at 20 kHz by `pwm <percent>` (the
  pad samples 30 % lit at 30 %) and at 2.5 kHz by the HAL demo's
  breathing task; the microsecond timebase therefore lives on
  CTIMER1. `cargo xtask run mcxn --example hal-demo` breathes the red
  LED and toggles the green one on each press of SW2.
- **Suite**: 72/72 (`cargo xtask test mcxn`), unoptimised at 150 MHz
  with core 1 alive: context switch 37 us (5721 cycles), IRQ latency
  6 us (worst 975 cycles), critical section 5 us, loaded jitter 2 us,
  tick deviation 0 permille, measured 2026-09-09. Single-kernel on
  2026-09-08 it was 36 us, 6 us, 4 us and 0 us; at 48 MHz on FRO_HF
  context switch 92 us (4452 cycles), IRQ latency 15 us, critical
  section 12 us.
- **Ethernet** (phase 11): the on-board LAN8741A over RMII, nine lines
  on port 1 function 9, the PHY at management address 0. The MAC is a
  Synopsys EQOS, the same IP ST ships on the STM32H7, so it is driven
  by the shared `dwmac` layer and this part contributes only its
  clocks, its reset pulse and two selectors. The reference clock comes
  FROM the PHY into `ENET0_TX_CLK`, so the SoC's own RMII selector
  stays at no clock. MEASURED end to end: DHCP leased in 1000 ms,
  `ntp` set the calendar from `pool.ntp.org`, and `http` fetched 827
  bytes from example.com and closed cleanly. `cat /dev/eth0` reports
  the PHY (id 0007:c121) and what the link negotiated.
- **Three Ethernet traps, in the order they bite**. `ENET_PHY_INTF_SEL`
  (SYSCON 0x5C0 bit 2) resets to MII: until it says RMII the MAC has
  no receive clock, and the failure is misleading because everything
  before it works, the management bus reads the PHY and the PHY
  negotiates a link, and only then does the DMA's soft reset hang,
  since that reset is clocked by the interface. Then both queues reset
  DISABLED on this copy of the IP, `MAC_RXQ_CTRL0.RXQ0EN` and
  `MTL_TXQ0_OPERATION_MODE.TXQEN`, and a disabled receive queue drops
  every frame before the DMA sees it, which looks exactly like a
  network with no DHCP server. The driver now sets both and sizes each
  queue from the block's own feature register (2 KiB each here). Third
  and unfixed: this part exposes no per-die unique identifier, so the
  MAC address is FIXED and two of these boards on one segment would
  collide; `cat /dev/eth0` prints it, and the fitted QSPI flash's own
  64-bit serial is the obvious source once FlexSPI has a sequence for
  it.
- **The PowerQUAD** (phase 18): NXP's DSP accelerator, the same block
  the LPC55S69 carries. Its scalar engine is not memory-mapped at all:
  square root, reciprocal, reciprocal square root, logarithm, both
  exponentials, sine, cosine and division are ARM coprocessor
  instructions on CP0, one word in and one word out, so they need no
  buffers and no polling. That is what `/dev/pq0` drives, and `pq`
  checks all nine against values that are exact in binary32: every one
  lands within a millionth (MEASURED). A chained square root costs
  **12 cycles** at 150 MHz in a release image (81 ns, 10000 of them in
  813 us); the same loop in the unoptimised image reads 277 cycles,
  which is the cross-crate call rather than the block, and the command
  says so. Two traps: the ROM hands the core over with `CPACR` zero,
  so CP0 is closed and every one of these instructions would fault
  until the driver opens it; and CP1, which NXP's own startup writes
  beside CP0, is not implemented on this part and reads back zero
  however it is written, so only CP0 may be checked (MEASURED, an
  evening's confusion in one line). The matrix, transform and filter
  engines are the memory-mapped half and are not written: the
  LPC55S69's manual warns the block claims a whole SRAM bank when they
  are enabled. On this part it claims nothing: `0xE000_0000`, the base
  NXP's driver defaults the workspace to, is the standard trace region
  here (a constant 2, not writable, the watchpoint unit at +0x1000,
  MEASURED), so the workspace is a buffer the caller lends. The matrix
  engine is written on that footing: `pqmat` multiplies [1 2; 3 4] by
  [5 6; 7 8] and gets [19 22; 43 50] (MEASURED), then asks to take the
  cross-core shared area over and is refused by the kernel's region
  table, which is the check a part that really does alias a bank would
  fail on (ADR 0005).
- **The NPU** (phase 18, being mapped): the eIQ Neutron N1-16, four
  compute pipes of four INT8 multiply-accumulate blocks, which NXP
  rates at 4.8 billion operations per second at 150 MHz. `/dev/npu0`
  reports its clock gate and reset (`AHBCLKCTRL3` and `PRESETCTRL3`
  bit 21) and where it sits: 0x400B_E000, one 4 KiB slot below the
  PowerQUAD, from the reference manual's memory map (Rev. 7, which
  arrived 2026-09-15). The manual then says the block has no
  user-configurable registers, and NXP's header defines none; but
  NXP's own runtime for this chip is Cortex-M33 code, one object per
  operator, whose diagnostic strings name about two dozen registers,
  so the block has a map and the M33 is its controller. `npu scan`
  probes the window word by word through the arch's fault-tolerant
  read, `npu rd` and `npu wr` poke it, and `conv8` times one INT8
  convolution on the M33 against the accelerator's bound of 16 MACs
  per cycle, which is the number a driver has to beat. The plan from
  here is in `ROADMAP.md`, phase 18.
- **NVIC**: 160 lines (ICTR 4), the arch table covers 150; the console
  is line 39. MPU has 8 regions and is off; the SAU is off and every
  interrupt is Secure, as the ROM leaves them.

Next, per `ROADMAP.md`: LPI2C and LPSPI on the headers, the analogue
blocks behind a wire, the internal flash, low power, and on through
the part, each proven here first.
