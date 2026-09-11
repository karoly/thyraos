# Infineon XMC4700 Relax Kit

Single Cortex-M4F. Second MCU vendor; the port needed zero kernel
changes.

- **Console**: USIC0_CH0 (P1.5 TX / P1.4 RX, DX0B input) → the on-board
  J-Link virtual COM, **115200 8N1** (`picocom -b 115200 /dev/ttyACM1`;
  check `ls /dev/ttyACM*` when more than one board is attached).
- **Flash**: `cargo xtask run xmc [--example NAME]`. Uses SEGGER
  `JLinkExe` (loadbin to `0x0C000000`, the *uncached* flash alias) and
  falls back to probe-rs. probe-rs alone cannot attach to an **erased**
  XMC: its attach breakpoints the reset vector, which reads 0xFFFFFFFF.
- **Clock**: **144 MHz**, configured by `m4/src/clocks.rs` (12 MHz
  crystal ÷2 ×48 = 288 MHz VCO, ÷2 → fSYS; flash wait states first, then
  the K2 step-up 24→48→72→96→120→144 MHz from Infineon's own sequence).
  Bounded waits fall back to the boot clock rather than hanging.
  `board::PERIPH_HZ` (36.6 MHz, measured) remains the documented fallback
  value for that path.
- **Gotchas found on silicon** (all fixed in-tree):
  - Infineon's boot ROM sets `CCR.UNALIGN_TRP`; unaligned accesses that
    LLVM emits then fault. `arch/armv7em` clears it for every board.
  - USIC register offsets: take them from the CMSIS header
    (`XMC4700.h`). An earlier set was uniformly 8 bytes high, writing
    every field into its neighbour.
  - PSR bit 13 is TBIF (*transmit*), not a receive flag; using it as RX
    makes every printed byte look like a keystroke.
  - RX must be interrupt-driven **and** use the USIC receive FIFO (16
    entries here): the channel otherwise holds one byte, and anything
    typed while the console prints (interrupts masked) is lost.
  - `SCU_CLK.SLEEPCR.SYSSEL` defaults to "switch to fOFI on WFI", which
    stops SysTick once the system runs from the PLL: the kernel idles
    into a sleep nothing can wake it from. `clocks.rs` sets it to keep
    the PLL running through sleep. (Infineon's system file never touches
    this; their examples don't idle.) The same register's `ETH0CR` bit
    is the identical trap one field over: by default the **ethernet
    clock gates during WFI**, so with an idling kernel the MAC's DMA
    freezes mid-burst; see the Ethernet section.
  - `PSRAM1` (code SRAM) lives at `0x1FFE8000`, at the *top* of the
    code region abutting DSRAM1 at 0x20000000. Address 0x10000000 is
    reserved space and bus-faults (probed the hard way while chasing
    the ethernet DMA; the RM memory map agrees).
- **microSD slot**: SDMMC controller at `0x4801C000`, a standard SDHCI
  register layout (unlike the STM32H7's own IP). The driver speaks the
  SD-card identification flow (CMD8 / ACMD41; the card *publishes* its
  RCA in CMD3's R6, where an eMMC has one assigned): same `BlockDevice`
  trait on top, different protocol underneath. Facts that matter:
  - Clocking: fSDMMC is the **USB clock**: `USBCLKCR` = main PLL ÷6 =
    48 MHz base; the SDHCI divider then makes 375 kHz (identification)
    and 24 MHz (data). Module enable needs `CLKSET.MMCCEN` plus the
    CGATCLR1/PRCLR1 MMCI bits.
  - Pins (CLK P3.6, CMD P3.5, DAT0 P4.0, DAT1 P1.6, DAT2 P1.7, DAT3
    P4.1) are **hardware-controlled** (`HWSEL` = HW0), not ALT-muxed:
    the controller owns direction and function; there is no ALT number
    to look up.
  - Status bits only latch if the `EN_INT_STATUS_*` enables are set
    first; a fresh controller reports nothing at all.
  - Registered as `sd0`, writable: the slot holds a scratch card. Write
    policy is the board tree's, not the driver's: put `thyra,read-only;`
    back on the sdmmc node if a card someone cares about goes in, and
    the registry refuses every write (`cp` reports "device is
    read-only", `mkfs sd0` fails at the first block) without touching
    the hardware. Verified 2026-09-05 on a 16 GB SDHC: `mkfs sd0`,
    mount, copies onto and off `flash0` with matching `fsum`
    checksums; earlier against a 64 GB SDXC (FAT32): mount, `ls`,
    `cat`, repeated multi-MB `fsum` runs with identical checksums,
    ~240 KB/s polled. `mkfs` picks FAT16 up to 2 GiB, FAT32 to
    32 GiB and exFAT above, or writes the kind you name (`mkfs sd0 yes
    exfat`). Bench: `sdinfo` (CID name, capacity), `sddiag [blocks]`
    (bulk-read soak with controller state on failure).
- **Ethernet**: the on-chip MAC (the older Synopsys core, version
  register 0x1037; MAC at `0x5000C000`, DMA at +0x1000) wired to a
  KSZ8081-class PHY over **RMII**, PHY address 0. The same `thyra-net`
  stack and shell commands as the DISCO (`net`, `ntp`, `http`,
  `speedtest`, the `netd` attendant); the board-specific glue is the
  `glue` module in `images/src/net.rs`. Verified on silicon: DHCP
  lease on the wired LAN in ~270 ms, DNS + SNTP, HTTP GET through the
  gateway, promiscuous sniff. (DHCP *renew* gets no ACK on the office
  network; the identical code renews fine on the DISCO's LAN, so that
  is site policy, and lease expiry re-acquisition is the backstop.)
  Facts that matter, all found on silicon:
  - **`SCU_CLK.SLEEPCR.ETH0CR` must be set** or the ethernet clock
    gates on every WFI: the MAC's own counters keep counting (they run
    on the PHY-supplied 50 MHz RMII clock) while the DMA freezes
    mid-burst, so frames pile into the RX FIFO and die as overflows
    with the descriptor never written back. With an idling kernel that
    presents as "MDIO works, counters count, zero frames delivered".
  - **MDIO's data line is hardware-controlled, HW0**: P2.0 carries
    ETH0.MDO via `HWSEL = 01` (the *first* hardware controller; the
    vendor tree calls it "periph1"). Routed as HW1 the pin never
    drives and every PHY register read floats to 0xFFFF. MDC is a
    plain ALT1 output on P2.7.
  - **Plain 4-word descriptors, chained** (`TCH`/`RCH`, buffer2 = next
    descriptor). The vendor library's 8-word ATDS shape only works
    with its checksum-offload/timestamp engines feeding the extra
    words; with both off the RX DMA wedges in the "time-stamp write"
    state after the first frame.
  - RX input muxing is chip-level, `ETH0_CON` at `0x50004040`: this
    board is RXD0/RXD1/RXER on column A (P2.2/P2.3/P2.4), CLK_RMII and
    CRS_DV on column C (P15.8/P15.9, the analog port: PDISC applies),
    MDIO on column B, `INFSEL` = RMII. Selects live in the board tree.
  - The bus matrix connects the ethernet master to **DSRAM1 and DSRAM2
    only** (RM figure 1-2). Rings and buffers live in DSRAM2
    (`ETH_SRAM`, the block the RM itself names "Communication SRAM"),
    which the linker never touches; layout mirrors the DISCO
    (driver claims the bottom 32 KiB, frame scratch and the netd stack
    above).
  - MAC address is a locally-administered constant: unlike the H7
    there is no documented per-die unique id on this part.
- **QSPI flash**: the on-board 32-Mbit Micron N25Q032A (4 MiB), on
  **USIC2_CH1** in plain-SPI mode 3 at 12 MHz (board manual Table 8:
  SCLK P4.2 ALT4, MOSI P4.7 ALT1, MISO P4.6 via input mux DX0E; CS
  P4.3, WP# P4.5 and HOLD# P4.4 are GPIOs, the straps idling high).
  Generic `spinor` driver on top (JEDEC command set, 4 KiB subsector
  RMW for the 512-byte block view, erase skipped when bits only
  clear), registered as `flash0`: the writable volume on this board,
  and the board's **root**, mounted at `/` before the first prompt. A
  board whose NOR has never been formatted says so at boot and comes up
  anyway; the one-time setup is `mkfs flash0 yes`, a reboot, then
  `cargo xtask apps xmc` from the host to fill `/bin`. Until that is
  done the commands that are programs now (`ps`, `stacks`, `kill`,
  `echo`, `uptime`) are not there, and a mistyped word says why. Verified end to end: JEDEC id 20 BA 16, mkfs,
  FAT16 mount, multi-KB checksums, `/mnt/flash0/hello` executing.
  USIC-as-SPI facts that cost silicon time:
  - **`PCR.MSLSEN` is not optional in SSC master mode**: the internal
    MSLS frame signal feeds the data shift unit itself (RM 18.4.3's
    checklist), so with it off, TBUF loads but TDV never drains and
    nothing ever shifts. Select output *pins* are genuinely optional;
    none are routed and CS stays a GPIO.
  - **`DX0CR.INSW = 1`** for the SSC data input; the UART's INSW=0
    habit reads nothing here.
  - The vendor's `TCSR.HPCMD` stays OFF: it repurposes the TBUF
    register index as shift-mode/pin-direction control (their
    dual/quad switch); plain SPI wants the index meaningless.
- **Drivers**: USIC-UART, USIC-SPI, GPIO, SCU, CCU4 (µs timebase),
  FCE (CRC-32), DTS (die temperature), SDMMC (microSD), ETH (RMII
  ethernet), RTC (calendar), SPI-NOR (shared `spinor`). Shell bench:
  `crc`, `sddiag`, `date`, plus the net commands above. The rest of
  what those commands used to report is `cat /dev/<name>`: `sdinfo`,
  `flashid`, `temp` and `now` are gone (ADR 0003).
  - CCU4 needs **two** gates: the peripheral gate (CGATCLR0) *and* the
    CCU clock domain (`SCU_CLK.CLKSET.CCUCEN`); without the latter every
    register reads 0. Its slices also need the module prescaler started
    (`GIDLC.SPRB`), not just their idle bit cleared.
  - The CCU4 prescaler only divides by powers of two, so a tick is
    never exactly a microsecond: from 144 MHz the choices are 1.125 MHz
    and 562.5 kHz. It used to pick the first rate at or *below* 1 MHz
    and call each tick a microsecond, so **every µs this board reported
    was 1.78 real ones and every measurement was 44 % short**, on this
    bench and anywhere else quoting `micros`. It now picks the faster
    rate and scales ticks into real microseconds. Nothing caught it for
    as long as it did because nothing compared the timebase against
    another clock; `cat /dev/timer0` does, against the kernel tick.
  - `micros` extends a 16-bit counter in software as it is called, so a
    caller that goes quiet for more than 65 ms loses a wrap. Sleeping
    through a measurement window reports the timebase as 176 times too
    slow; poll it instead.
  - FCE's gate lives in **CGATCLR2** (bit 6), a different set from most
    peripherals. It computes CRC-32/MPEG-2, verified identical to the
    STM32 CRC unit on the same data (0x24964540).
  - DTS conversion is `T[°C] = (RESULT − 605) / 2.05` (datasheet V1.1
    §3.2.5), valid with `DTSCON.BGTRIM = 8`, `REFTRIM = 4`, which the
    driver programs. ±1 °C linearity, ±6 °C offset.
  - **RTC** reads and sets, and the calendar survives resets and
    reflashes because the hibernate domain does. `cat /dev/rtc0` reads
    it, `date` and `ntp` set it; verified end to end on 2026-09-08 with
    the cable in: `ntp` reported "rtc set: PASS", the calendar read the
    network time back, and it was still correct after a reboot. The
    one rule that matters is RM
    section 10.3: **TIM0 must be written before TIM1, and the transfer
    to the hibernate domain starts only once both have been written.**
    A lone TIM0 write does not simply fail, it arms a transfer that can
    never start: `MIRRSTS` keeps that register's bit set for good and
    every later update, the counter's own included, queues behind it,
    which freezes the calendar as software sees it. So setting only the
    time still writes both halves, reading the other half back out of
    the mirror first. The counter keeps running throughout, which is
    the manual's own order in 10.8.1 (enable, then program). Cost most
    of a session before the manual was to hand; XMCLib writes both
    registers in `XMC_RTC_SetTime` and never splits them, which is the
    same rule expressed as code.
  - **A half-written time pair strands the board, and only removing
    power clears it.** The hibernate domain outlives resets and
    reflashes, so a transfer waiting for its TIM1 partner survives
    both: the board then boots to complete silence, with the J-Link
    reporting the core running. The driver always writes the pair, so
    this needs poking TIM0 by hand; if you do, unplug the USB.
    `rtc::init` clears a mirror it finds stuck by resetting the
    hibernate domain, which costs the count.
  - `cpuclk::calibrate` **busy-polls the RTC seconds**, so anything that
    stops the RTC while it runs starves it and the console goes silent
    (hit while probing the above). Its bound was seven seconds of
    spinning per edge, twice, at priority 1; it is two now. Stopping the
    counter is still only safe once calibration has printed its result.

  - **GPDMA0** does memory-to-memory blocks, polled (`dmatest` copies
    1 KiB of flash into RAM and compares every word against a CPU read).
    Two DesignWare habits to know: a channel is only enabled if the
    write-enable bit eight positions up is set in the same `CHENREG`
    write, and one block is at most 4095 transfers, so anything longer
    is several.
  - **WDT** bites and says so afterwards. `wdg bite [ms]` arms it with
    nobody servicing; `cat /dev/wdt0` after the reset reports
    "watchdog" from `RSTSTAT`. Three things it wanted:
    - `SCU_CLK.CLKSET.WDTCEN`, a clock *domain* enable on top of the
      peripheral gate, exactly the trap CCU4 has one bit over. Without
      it the counter sits at zero while every register reads back what
      was written, so it looks armed and is not.
    - `CTR.DSP` reads opposite to its name: 0 stops the timer during
      halting-mode debug, 1 keeps it running. It stays clear so a
      breakpoint does not reboot the board.
    - fWDT is nowhere near its nominal 24 MHz (the RM says of fOFI that
      it "is never an accurate 24 MHz"), so `arm` measures the counter
      against the kernel tick and computes the window from that. A
      timeout taken from the nominal number was out by more than an
      order of magnitude.
  - `RSTSTAT` **accumulates** reset causes until something clears it,
    so the board latches and clears it at boot; otherwise "why did it
    reboot" answers with every reset since power-on at once.

  - **ERU0** detects pin edges and latches them (`erutest` drives P1.0
    as an output and watches the same pad through ERU0 channel 3, so it
    proves itself with nothing wired). Clearing the flag needs `LD`
    pulsed, not the flag bit written: writing `FL` alone does nothing
    and looks like an edge that will not go away.

  - **CAN** (MultiCAN+) carries a frame in internal loopback, so it
    proves itself with no transceiver and nothing on the header
    (`cantest`). Four things the register map does not tell you, all of
    which present as a node that sits there with TXRQ high and no error
    reported:
    - **Loopback is a bus between nodes, not self-reception.** `LBM`
      puts a node on an internal CAN bus shared with every other
      looped-back node; it does not make a node hear itself, any more
      than a real one does. It takes two nodes, which is what the RM's
      own example in 19.4 does.
    - **`MCR.CLKSEL`** selects the kernel clock, separately from the
      fractional divider. Without it the divider is programmed and the
      protocol engine still has no clock.
    - **`MOAR.PRI` must be non-zero**, or the object never arbitrates.
    - Message objects are allocated by a **command panel**, not a
      register write: list 0 is the free pool and node `n` owns list
      `n + 1`. An object left in the free list is inert however
      carefully its own registers are programmed.

  - **CCU8** drives LED1 as hardware PWM (`pwm <percent>`, `cat
    /dev/pwm0`). Which pin a slice can reach is fixed silicon and lives
    in the RM's port table rather than any header: P5.9 is
    `CCU80.OUT20` on **ALT3**, slice 2's first output. Calibrate the
    table's columns against a pin already in use (P1.5's console
    function sits in column 2 and the board uses ALT2) before trusting
    a column number.
    - The compare value is the **on** time: the output is passive below
      it and active above. Reasoning it the other way round asked for
      25 % and produced 74 %, which is why `cat /dev/pwm0` measures the
      duty off the pad instead of reporting the number it was given.
      `Pn_IN` follows the pad whoever drives it, so a pin a peripheral
      owns can still be sampled, and that is the only check here that
      would catch a slice configured perfectly and routed to the wrong
      pin.
    - **`SLEEPCR.CCUCR` must be set, or the CCU clock stops on every
      WFI.** The third instance of the sleep-gating trap on this part,
      after `SYSSEL` and `ETH0CR`, and the most deceptive. With the bit
      clear, CCU4 and CCU8 freeze whenever the kernel idles, so a PWM
      holds whatever level it had until the next interrupt: frozen high
      is a full-brightness flash of up to a tick. It reads as an LED
      that blinks brightly at low duty, at any carrier, even at a
      static duty, and **no busy-polling measurement can see it**,
      because measuring keeps the core awake and the clock running.
      Every check taken off the pad said the PWM was perfect. What
      finally split it was bit-banging the same 10 % from the CPU with
      interrupts off, which was steady, against the CCU8, which was
      not. `clocks.rs` sets the bit now. The CCU4 microsecond timebase
      was gated the same way, so any `micros` interval spanning an idle
      was short before this.
    - **`CHC.OCS1` is an inversion selector**, not a channel selector:
      clear connects channel 1's status bit to OUT0, set connects the
      inverted one. **`STC.STM`** defaults to "period match *and* one
      match"; a shadow transfer landing at one match can cut a pulse
      mid-period, so `pwm_up` sets "only in period match", which is
      what Infineon's own PWM app configures. The compare value is the
      **off** time: 100 % is CR = 0 and 0 % is CR = PR + 1 (RM
      24.2.14.1). One count is a pulse the pin must be able to make, so
      the prescaler is chosen for that first and resolution second.
    - **A kilohertz carrier flickers visibly on an LED.** It is well
      above flicker fusion for a light that holds still and not enough
      for one that does not: short bright pulses smear into a dotted
      trail as the eye moves across them, worst at low duty and gone as
      they widen, which reads as blinking at the dark end of a fade.
      Seen from the board at 1 kHz and gone at 20 kHz, which is what
      `pwm` and `breathe` use; 20 kHz still leaves about 7200
      brightness steps from this clock. Both measure the carrier off
      the pad rather than quoting the frequency they asked for, because
      a period in counts says nothing about what an eye makes of it.
    - **The demo image carries the platform too.** `--example
      hal-demo` used to have no `/dev`, `ls`, `cat` or net commands on
      this board, because nothing in it referenced the platform crate
      and the linker left it out. It anchors one symbol now, and its
      two tasks are sized to what they measurably use so that it still
      fits: about 8 KiB of DSRAM1 is left for the main stack against
      the shell image's 12.
    - **The demo app on this board is `breathe`** (`--example
      hal-demo`), which pulses LED1 the way a sleeping laptop does,
      from this same slice: smoothstep to flatten both ends of the
      ramp, squared to undo the eye's response. It replaced the
      `blinky` task that toggled LED1 as a GPIO every 250 ms, because
      both wanted the same pad and a GPIO fighting a timer for one pin
      reads as a driver bug from across the room. That collision is
      what the flicker investigation started from.

  Planned: VADC. **Not** ERU-for-buttons:
  the plan that used to sit here assumed the buttons could raise pin
  interrupts, and they cannot. `BUTTON1` and `BUTTON2` are on P15.13
  and P15.12, and no P14 or P15 pin appears anywhere in the ERU input
  map (checked against Infineon's `xmc4_eru_map.h`), because those are
  the analog ports. ERU is still worth having for the digital ports;
  it just cannot replace the polled button on this board.
- **`/dev`** holds everything this board drives, not just its storage:
  `sd0`, `flash0`, `console`, `rtc0` (calendar, settable), `temp0` (die
  temperature), `timer0` (the microsecond timebase), `crc0` (the FCE),
  `dma0` (GPDMA0), `wdt0` (the watchdog and the last reset's cause),
  `can0` (MultiCAN+) and `pwm0` (LED1's timer).
  `cat /dev/<name>` reads one. The `temp` and `now` commands are gone
  because that is all they did; `crc` stays, because it proves the
  engine against a software implementation rather than reporting a
  value. See ADR 0003.
- **Devices** (all hardware-verified, named by silkscreen label):
  `LED1` = P5.9, `LED2` = P5.8, `BUTTON1` = P15.13, `BUTTON2` = P15.12
  (buttons active low). Check them with `led` / `button` in the shell.
  - **P14/P15 are analog ports**: a pin there has its digital input stage
    disabled at reset (`PDISC`, which is read-only on ports 0 to 13 and
    writable only here), so a button on P15.x reads a constant level
    until the driver clears its PDISC bit. Both buttons are on P15.
