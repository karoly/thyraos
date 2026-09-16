# MCXN947 driver roadmap

This document plans the drivers and features for the NXP MCXN947 on the
FRDM-MCXN947 board. It was written after reading the documents in
`docs/MCXN947/` and NXP's board files and examples for this board, and
every hardware claim below names where it came from, so that a later
reader can check it without trusting this file.

## Sources and how to read the claims

The register truth is NXP's `MCXN947_cm33_core0.h` from the MCUXpresso
SDK, cited as "header", and its drivers (`fsl_clock.c` and friends),
cited as "SDK driver". The reference manual (MCX N Reference Manual,
Rev. 7, 2025-10-10) arrived in `docs/MCXN947/` on 2026-09-15 as
`MCXNP184M150F70RM.pdf`, with the security reference manual beside it;
the phases written before that date cite the header and the SDK driver
where the manual would have settled a sequence, and are right where
the board proved them. The datasheet (MCXNP184M150F70,
revision 8.2) is cited as "DS" with a table or section; the application
notes by number: AN14132 and AN14241 (the NPU), AN14148 (secure boot),
AN14151 (the PDM microphone interface), AN14172, AN14184, AN14509,
AN14650 and AN15087 (SmartDMA), AN14185 (the DC-DC converter), AN14196
(FlexPWM), AN14254 (QDC and quad timers), AN14271 (CRC), AN14300 (eDMA),
AN14361 and AN14407 (ELS signatures, DICE), AN14423 (on-device
training), AN14460 (ISP flash programming), AN14470 (FlexIO PWM). Board
wiring comes from NXP's `board.h`, `clock_config.c` and the per-example
`pin_mux.c` files in the `mcux-sdk-examples` repository
(`frdmmcxn947/`), cited as "SDK board files"; NXP's board page names
the parts on the board. The errata sheet is MCXNx4x_0P02G revision 1.0.

Each claim is one of four kinds, as the repository's writing rules ask:
a verified finding says how it was verified on this board; a vendor
assertion names the document; an inference says what it was inferred
from; a bet says which experiment settles it.

## Where the port stands today

Verified on the board (2026-09-08): the LP_FLEXCOMM 4 LPUART console
both ways at 115200, the boot-time clock decode (12 MHz FRO12M from the
ROM, FRO_HF already running at 48 MHz), the switch to FRO_HF at 48 MHz
with one flash wait state, the tick against a wall clock, `reboot`, the
RGB LED and both buttons through PORT and GPIO, the platform shell with
`/dev`, and the validation suite at 72/72. The drivers are
`thyra_drivers::mcxn::{syscon, port, gpio, lpuart}`.

Three facts about the running image matter for everything below:

- The image is a plain image the ROM enters in the Secure state with
  the SAU off and every interrupt Secure (`NVIC_ITNS` all zero, read on
  silicon), so the non-secure aliases the drivers use work. Nothing in
  this roadmap changes that; the secure-boot phase would.
- RAMA (the first 32 KiB of SRAM) and SRAMX are the ECC blocks and the
  ROM leaves their controllers' automatic clock gating on; in that
  state byte stores to them are lost or hang the core (README, "The
  SRAM trap"). The platform disables the gating before anything else
  runs. Any driver that hands a buffer to a DMA master should still
  keep it out of those two blocks until a phase has proven them under
  DMA traffic.
- As on the LPC55, most peripherals are unclocked at reset and most
  clock selectors reset to 7, "no clock" (header comments on the
  `*CLKSEL` fields; `FCCLKSEL[5..9]` read 7 on silicon). A driver
  enables its AHB clock, selects and un-halts its functional clock, and
  releases its reset, in that order (`syscon::enable`,
  `syscon::flexcomm_clock`).

## Board wiring (SDK board files unless noted)

| Function | Wiring | Source |
|---|---|---|
| Console | LP_FLEXCOMM 4 as LPUART, TX P1.8, RX P1.9, function 2, via the MCU-Link VCP | verified |
| RGB LED | RED P0.10, GREEN P0.27, BLUE P1.2, active low; P0.10 is also `CT0_MAT0` on function 4 | verified (LED), SDK ctimer example (match output) |
| Buttons | SW2 P0.23, SW3 P0.6, active low; SW3 doubles as ISP entry | verified |
| Temperature sensor | P3T1755 on I3C1: SCL P1.17, SDA P1.16, PUR P1.11, function 10 | SDK i3c example, board page |
| QSPI flash | W25Q64JVSSIQ on FlexSPI0 port A: SS0 P3.0, SCLK P3.7, DQS P3.6, DATA0 to 7 on P3.8 to P3.15, function 8 | SDK flexspi example |
| Ethernet | LAN8741 RMII PHY, address 0: TX_CLK P1.4, TXEN P1.5, TXD0 P1.6, TXD1 P1.7, RXDV P1.13, RXD0 P1.14, RXD1 P1.15, MDC P1.20, MDIO P1.21, function 9 | SDK enet example, `board.h` |
| CAN | TJA1152 transceiver on CAN0: TXD P1.10, RXD P1.11, function per the SDK flexcan interrupt_transfer pin table | SDK flexcan examples, board page |
| microSD | uSDHC0: CLK P2.4, CMD P2.5, D0 P2.3, D1 P2.2, D2 P2.7, D3 P2.6, function 3; card detect P2.1 as GPIO. **The slot is "DNP" on NXP's board page**: check the board before planning on it | SDK sdcard example, board page |
| USB | USB1 high-speed with on-chip PHY on the Type-C connector; USB0 full-speed on dedicated pins | board page, header |
| PDM microphone header | PDM0 CLK P0.16, DATA0 P0.17, function 9 (no microphone on the board itself) | SDK pdm example |
| Touch pad | TSI0 channel 3 on P1.3 (self-capacitance), mutual mode TX 0 / RX 14 | SDK tsi example, `board.h` |
| Arduino and mikroBUS I2C/SPI | LP_FLEXCOMM 2 on P4.0 to P4.3 (function 2) and LP_FLEXCOMM 1 on P0.24 to P0.27 | SDK lpi2c and lpspi examples |
| FlexPWM header | PWM1 A0 P2.6, B0 P2.7, A1 P2.4, A2 P2.2, function 5 (shared with the SD pins) | SDK pwm example |
| ADC, DAC, comparator, op-amp | ADC0_A2 P4.23, DAC0_OUT P4.2, CMP0_IN0 P1.0, OPAMP0 in P4.12 out P4.15 | SDK examples |
| Frequency meter inputs | FREQME_CLK_IN0 P1.18, CLK_IN1 P1.19, function 1 | SDK freqme example |
| Crystal | a 32 kHz crystal on the VBAT domain and a high-speed crystal (`BOARD_XTAL0_CLK_HZ`) for the SCG; the SCG's own PLL config uses FRO_HF, not the crystal | `board.h`, `clock_config.c` |

There is no accelerometer and no audio codec on this board (board
page); the `BOARD_ACCEL_I2C_BASEADDR` lines in `board.h` are inherited
from the EVK and point at LP_FLEXCOMM 2 with nothing on it.

## Principles for this port

- Verify on the connected board, phase by phase; each phase ends with
  a `/dev` entry or a shell verb that shows the result.
- Registers from the header, sequences from the SDK driver named in
  the phase, never from memory of another NXP part: the MCX N mixes
  LPC and Kinetis blocks and the mix is where guesses go wrong.
- No RTOS name-dropping; NXP's driver sources are cited by file name.
- Clock facts are measured where a measurement exists (the frequency
  meter, phase 1), and decoded from the selectors otherwise.

## Phase 1: the clock tree, from 48 to 150 MHz (done 2026-09-08)

Done and verified: the crystal starts (SOSC range 1, valid within the
bounded wait), the SPC over-drive sequence, PLL0 at 150 MHz (`SCS` 5,
`RWSC` 3), the meter against the crystal (150.6 MHz: FRO_HF is 48.2 MHz
on this unit), the tick armed from the measurement, `cat /dev/clk`.
Two traps found on the way, both in the README: the meter's sources
need `CLOCK_CTRL` bits or the reference never ticks, and probe-rs at a
fast SWD clock breaks downloads and resets once the core is at
over-drive (500 kHz is the harness's setting). Bet settled: the SRAM
voltage code 3 is acknowledged by `SRAMCTL.ACK`.

**What**: the frequency meter against the crystal, then PLL0 at
150 MHz through the SPC's over-drive voltage sequence.

**Registers**: `FREQME0` at 0x4001_1000 (header), reference and target
selected through `INPUTMUX0` (0x4000_6000, header), inputs `CLK_IN0`
on P1.18 and `CLK_IN1` on P1.19 (SDK freqme example). PLL0 is the SCG's
APLL: `APLLCTRL` (SOURCE 1, SELI 27, SELP 13), `APLLNDIV` 8, `APLLPDIV`
1, `APLLMDIV` 50, from `BOARD_BootClockPLL150M` in `clock_config.c`;
`kPLL0_to_MAIN_CLK` is `RCCR.SCS` 5. Before the switch the SDK sets the
DC-DC and core LDO to their over-drive voltages (`SPC0` at
0x4004_5000, `ACTIVE_CFG` 0x100: `CORELDO_VDD_LVL` bits 3:2 and
`DCDC_VDD_LVL` bits 11:10, header), the SRAM to 1.2 V
(`SPC_SetSRAMOperateVoltage`, `SRAMCTL` 0x40 with REQ and ACK, header),
and `FMU0 FCTRL.RWSC` to 3 (SDK, DS Table "flash wait states" through
`CLOCK_SetFLASHAccessCyclesForFreq`: 3 above 100 MHz in over-drive).
The order that matters (SDK `clock_config.c`): main clock to FRO12M
first, voltages up, wait states up, then the PLL, then the switch. DS
section 3.1 gives the mid-drive limit as 100 MHz and over-drive as
150 MHz; the current 48 MHz is at mid drive.

**Verification**: `cat /dev/clk` prints the main clock measured against
the crystal; `uptime` agrees with a wall clock; the suite's timing
tests move by the expected ratio; the LPUART stays on FRO12M and keeps
its rate. Bet: the over-drive sequence works from the defaults without
touching the DC-DC's `DCDC_VDD_DS` field; AN14185 settles it if not.

## Phase 2: timebases, watchdogs and calendar (done 2026-09-09)

Done and verified: CTIMER0 as `/dev/timer0` from FRO12M (1.0006 MHz
against a wall clock), the windowed watchdog with `wdg bite` and the
CMC reset cause, and the IRTC calendar on the 32 kHz crystal, kept
across `reboot` and a watchdog reset. OSTIMER, MRT, UTICK, LPTMR, EWM
and the code watchdogs wait for a need. Trap found: the VBAT B-twin
registers (README); an image that skips them hangs the bus at boot
and needs the ISP-button recovery.

**What**: a microsecond timebase for the kernel's `micros`, the
software timers' reference, the watchdog, and a calendar.

**Registers**: five `CTIMER`s at 0x4000_C000 to 0x4001_0000 (LPC-style
PR, MR, MCR, header) with IRQs 31, 32, 34, 55, 56; `OSTIMER0` at 0x4004_9000 (a 64-bit Gray-code counter on the 1 MHz or 32 kHz clock, IRQ 57, `OSTIMERCLKSEL` at SYSCON 0x5E0, header, `GRAY_CODE_LSB` in SYSCON at 0xB60 for the conversion);
`MRT0` at 0x4001_3000 (IRQ 30), `UTICK0` at 0x4001_2000 (IRQ 29), `LPTMR0/1` at 0x4004_A000 and 0x4004_B000 (IRQ 143 for LPTMR0; survive low-power modes, header); `WWDT0` at 0x4001_6000 (IRQ 152, beyond the arch table's 150 lines: the table grows first);
`EWM0` at 0x400C_0000 (IRQ 100); two `CDOG` code watchdogs at
0x400B_B000 and 0x400B_C000 (IRQs 93, 94); the RTC at 0x4004_C000 in the VBAT domain (`RTC_IRQn` 52; the SDK's `irtc` example is the sequence source, and `VBAT0` at 0x4005_9000 owns the 32 kHz crystal, header `VBAT_OSCCTLA`). The CTIMER clock select is `CTIMERCLKSEL[5]` at SYSCON 0x26C (header), LPC-style.

**Verification**: `cat /dev/timer0` shows the count agreeing with the
tick over a minute; `wdg` reboots the board and `cat /dev/wdg` names the
cause after; `date` survives `reboot` through the VBAT domain (bet: it
does without a battery, since VBAT is bridged to VDD on the board,
inference from the board having no coin cell).

## Phase 3: button interrupts (done 2026-09-09)

Done and verified through the GPIO port interrupt: `edgetest` counts
499 edges a second of a 500 Hz carrier and a wait returns on the next
edge; the HAL demo's button task parks on SW2 and toggles the green
LED. PINT is still unused.

**What**: the board's buttons waking a thread on an edge instead of
polling.

**Registers**: this part has both the Kinetis per-port interrupt
(`GPIOn` `ISFR` and `ICR[pin]`, IRQs `GPIO00`/`GPIO01` 17 and 18 for
port 0, two lines per port up to port 5 at 27 and 28, header; NXP's
`board.h` wires SW2 and SW3 to `GPIO00_IRQn`) and the LPC-style `PINT`
with eight channels through `INPUTMUX` (`PINT0_IRQn` 47, one line for
all eight, header; the SDK pint example uses P0.6 and P0.23). `PINT0` sits at 0x4000_4000. The per-port interrupt costs nothing to route and covers every pin; PINT
adds pattern matching. The plan is the GPIO port interrupt for
`WaitEdge`, PINT later if something needs its pattern engine.

**Verification**: `button SW2 wait` returns on a press with the core
idle (WFI) between, seen as `top` showing idle; the suite's button
case if one exists.

## Phase 4: PWM and the breathing LED (done 2026-09-09)

Done and verified: CTIMER0 match 0 on P0.10 from FRO_HF, `pwm
<percent>` at 20 kHz (the pad samples the asked duty), the HAL demo's
breathing task at 2.5 kHz. The timebase moved to CTIMER1 for it. The
WFI-gating trap did not appear: the pad keeps its duty while the core
idles.

**What**: the red LED breathing on hardware PWM.

**Registers**: P0.10 is `CT0_MAT0` on function 4 (SDK ctimer
simple_pwm example), so CTIMER0's match 0 drives the LED as the LPC's
CTIMER2 did; the SCTimer (`SCT0` at 0x4009_1000, IRQ 33, `SCTCLKSEL` at SYSCON 0x2F0) and the two FlexPWMs (`PWM1` outputs on P2.2 to P2.7, function
5, SDK pwm example; AN14196) are the alternatives for the header pins.
The CTIMER PWM mode is the LPC one (PWMC, MR3 as period), header.

**Verification**: the LED breathes with no visible steps; `pwm 50`
measured on a pin with the frequency meter's edge count or PINT.
Trap to carry from the XMC: check whether any clock gate freezes the
timer during WFI (the MCX N's `CMC0` at 0x4004_8000 owns
the sleep modes, header).

## Phase 5: I3C and the temperature sensor (done 2026-09-09, I2C mode)

Done and verified: `/dev/temp` reads the P3T1755 at 0x48 through the
I3C1 controller in legacy I2C mode (26.5 C, 0.0625 C per count),
`i3cscan` walks the bus. I3C SDR, `SETDASA` and in-band interrupts are
not done: nothing on the board needs them yet.

**What**: the P3T1755 read over I3C1 in I2C mode first, then I3C SDR.

**Registers**: `I3C1` at 0x4002_2000, IRQ 96, pins P1.16/P1.17 function
10 and the pull-up line P1.11 (SDK i3c example
`master_read_sensor_p3t1755`, which is the sequence source; the header
has the `I3C_Type` map). The sensor's registers are in its own data
sheet (not in `docs/`): temperature at register 0, 12 bits, 0.0625 C
per LSB, an inference from the P3T1755's family and to be confirmed
against the SDK's `fsl_p3t1755.c`.

**Verification**: `cat /dev/temp` prints a plausible room temperature
that rises when the sensor is touched; the ADC's on-chip sensor
(phase 7) agrees within a few degrees.

## Phase 6: LP_FLEXCOMM as I2C and SPI on the headers (done 2026-09-16; I2C awaits a device)

**What**: the generic bus drivers the flash layer and future boards
need: LPI2C and LPSPI inside an LP_FLEXCOMM.

Built: `thyra_drivers::mcxn::lpi2c` (the `I2cBus` trait: write, read,
write then repeated-start read; the command FIFO driven by polling;
NACK, arbitration and FIFO errors mapped to `BusError`) and
`thyra_drivers::mcxn::lpspi` (the `SpiBus` trait, 8-bit frames, one
frame in and one out in step; chip select left to a GPIO, as the trait
wants, since PCS0's pad is the green LED). Both from FRO12M through
the same clock path as the console; the timing formulas are the
header's. `port::function_open_drain` for the I2C pads. Shell:
`i2c scan [KHZ] | rd ADDR REG [N] | wr ADDR HEX..` on LP_FLEXCOMM 2
(P4.0 SDA, P4.1 SCL) and `spi loop [N] [KHZ] [MODE] | xfer HEX..` on
LP_FLEXCOMM 1 (P0.24 SOUT, P0.25 SIN, P0.26 SCK).

Verified on the board (MEASURED, 2026-09-16): `spi loop` with Arduino
D11 wired to D12 clocks 4096 random bytes out and back with no
mismatch at every rate up to the top, 24 MHz, in modes 0, 1 and 3;
`spi xfer` returns what it sends. The SPI runs from FRO_HF (48 MHz
through the undivided `fro_hf_div`, so 24 MHz is the block's ceiling
on this source), keeps its transmit FIFO full with the receive FIFO
drained behind it, and puts no delays around chip select (a GPIO) or
between frames. What the wire carries with 8-bit frames: 1.04 Mbit/s
at 1 MHz, 5.4 at 6, 9.3 at 12, 12.6 at 24; past 12 MHz the core's
per-frame loop (about 0.6 us) is the limit, and 32-bit frames or DMA
would be the next step, not needed yet. `i2c scan` with nothing on
the header finds the bus idle and every address declining cleanly at
100 kHz, and a NACK leaves the bus idle (the STOP behind a NACKed
command has to be sent by hand, which the driver does). At 400 kHz
with only the pads' weak pull-ups one phantom address answered, a slow
edge read as an acknowledge: a device brings its pull-ups, and a read
of a real device (`i2c rd ADDR REG`) is the one step still owed.

**Registers**: `LPI2Cn` sits at the LP_FLEXCOMM base plus 0x800,
`LPSPIn` at the base itself (header: `LPI2C2` 0x4009_4800, `LPSPI2`
0x4009_4000), selected by `PSELID.PERSEL` 3 and 2 (`fsl_lpflexcomm.h`).
Pins: LP_FLEXCOMM 2 on P4.0 to P4.3, function 2 (Arduino/mikroBUS
header), LP_FLEXCOMM 1 on P0.24 to P0.27 (SDK examples). The LPI2C
master is the Kinetis one (MCFGR, MCCR, MTDR command FIFO;
`fsl_lpi2c.c`), the LPSPI the Kinetis one (TCR frame word, TDR/RDR
FIFOs; `fsl_lpspi.c`). This board has nothing on either bus by
default: `i2cscan` finds the P3T1755 only if I3C1's pins are also
routed to an I2C bus, which they are not; a mikroBUS click or the
Arduino header supplies the device.

**Verification**: `i2cscan` on LP_FLEXCOMM 2 lists whatever is plugged
in; SPI loopback with MOSI wired to MISO on the header; a SPI flash
click through the shared `spinor` layer.

## Phase 7: the small blocks: CRC, RNG, hash, ADC and temperature (CRC and ADC done 2026-09-09)

Done and verified: the CRC engine against two vectors; the LPADC
calibrated on the VREFH reference, `adc <channel>` and the die
temperature (28.7 C beside the board sensor's 26.4 C). Left: the VREF
block as a reference (its output read wrong here), the DACs,
comparators and op-amps (a wire), RNG and hashing (the ELS, phase 17).

**What**: the cheap-to-verify blocks that give `/dev` its readings.

**Registers**: `CRC0` at 0x400C_B000 (LPC-style MODE/SEED/SUM, header;
AN14271); the TRNG lives inside the EdgeLock secure subsystem (`ELS`,
IRQ 73), not as a standalone RNG block, so random numbers come through
the ELS command interface (`fsl_els.c`) and belong to phase 14; the
same for hashing (ELS SHA-2). Two `ADC`s at 0x4010_D000 and
0x4010_E000 (IRQs 45, 46, the Kinetis LPADC: CFG, CMD, TCTRL, FIFO;
`fsl_lpadc.c`), ADC0_A2 on P4.23 (SDK example), a temperature sensor
per ADC (DS feature list; the conversion constants are in the SDK's
`lpadc` temperature example). `VREF0` at 0x4011_1000 supplies the 1.0 V reference (header); `ADC0CLKSEL` is at SYSCON 0x2A4. Three comparators `CMP0..2`
(0x4005_1000 onward, CMP0_IN0 on P1.0), two 12-bit and one 14-bit DAC
(`DAC0` 0x4010_F000, `DAC0_OUT` on P4.2; `DAC2` 0x4011_4000 is the
14-bit one), three op-amps (`OPAMP0` 0x4011_0000, in P4.12, out P4.15).

**Verification**: `crc` matches the cross-board vector (the LPC found
its engine's CRC-32 is the reflected IEEE one and the vector needs
MPEG-2; check which of the CRC0 modes this header offers); `adc` reads
the DAC's output pin looped to the ADC pin on the header within 1 %;
`cat /dev/temp` agrees with the P3T1755.

## Phase 8: DMA (memory to memory done 2026-09-09)

Done and verified: `dmatest`, 4 KiB flash to RAM through channel 0 in
97 us, every word matching; the buffer is in RAMA, so the ECC block takes DMA writes with its gating off.
The console's receive path through a DMA ring and the peripheral
request mux wait for a consumer.

**What**: memory to memory first, then the LPUART's receive side.

**Registers**: two eDMA3 modules, `DMA0` at 0x4008_0000 and `DMA1` at 0x400A_0000, 16 channels each with one IRQ per channel (IRQs 1 to 16 and
77 to 92, header; AN14300; `fsl_edma.c`). This is the Kinetis eDMA with
TCDs, not the LPC's descriptor ring, so nothing from the LPC driver
carries over. Request sources are in `DMA0 CHn MUX` (header
`DMA_CH_MUX_SRC`); the LPUART's are `kDmaRequestMuxLpFlexcomm4Rx`
(header enum). SmartDMA (`SMARTDMA_IRQn` 53, AN14650) is a separate
co-processor and is out of scope until a camera or keypad wants it.

**Verification**: `dmatest` copies a 4 KiB block and compares; the
console's receive path runs through a DMA ring with the CPU idle;
a buffer in RAMA under DMA traffic, to settle the ECC-block question.

## Phase 9: FlexSPI and the QSPI flash (done 2026-09-09)

Done and verified: `/dev/flash0` is the W25Q64 through FlexSPI0's IP
command path (quad I/O reads, page programs, sector erases; JEDEC id
ef 40 17, quad enable already set in the part's non-volatile status).
littlefs on the erase-sector view: `mkfs`, `mount`, `cp` of both demo
apps, the checksum matching the image's own copy, `hello` running from
the flash,
and the volume mounting again with the same checksum after `reboot`.
FAT16 on the 512-byte view, including a `rm` and a `cp` over the same
clusters (the read-erase-program rewrite path). One trap on the
filesystem side: a root pair with no valid commit reported Corrupt,
which stopped the mount table from falling back to the block view, so
a FAT-formatted flash device would not mount until the littlefs mount
learned to call that "no filesystem". Erase 56 ms per sector, a page
program 1 ms (MEASURED). XIP through the AHB port and the cache are
not touched, on purpose.

**What**: the W25Q64 as a block device, then as the run-time store.

**Registers**: `FLEXSPI0` at 0x400C_8000, IRQ 58, port A pins P3.0 to
P3.15 on function 8 (SDK octal example; the board's part is quad, so
DATA0 to DATA3 plus SS0, SCLK and DQS). The LUT programming and the
IP-command path are in `fsl_flexspi.c`; the W25Q64's command set is
the JEDEC one the tree's `spinor` layer already speaks. The clock is `FLEXSPICLKSEL` at SYSCON 0x4A8 (header). Prefer IP commands over AHB (XIP)
access: a block device does not need memory mapping, and the cache
(`CACHE64_CTRL0` 0x4001_B000) then stays out of the picture.

**Verification**: `cat /dev/qspi0` prints the JEDEC id (Winbond 0xEF
0x40 0x17 for a 64 Mbit part, inference from the part number);
`mkfs`/`mount` a littlefs volume, `cp` a file, survive `reboot`.

## Phase 10: the SD card

**What**: the microSD slot, if the board has one.

**Registers**: `USDHC0` at 0x4010_9000 (IRQ 61, `USDHCCLKSEL` at SYSCON 0x558), pins P2.2 to
P2.7 on function 3, card detect P2.1 as GPIO (SDK sdcard example). This
is the i.MX uSDHC the pico port already drives
(`thyra_drivers::imx7::usdhc`), which is the driver to reuse. The slot
is marked DNP on NXP's board page.

**Verification**: look at the board first. If a slot is fitted:
`mount /dev/sd0`, `ls /mnt/sd0`, the shared `sd` layer's soak.

## Phase 11: Ethernet (done 2026-09-10)

Done and verified, and further than the phase asked: not a raw frame
but the whole stack. DHCP leased in 1000 ms, `ntp` set the calendar
from the pool, `http` fetched example.com and closed cleanly, and
`cat /dev/eth0` reports the LAN8741A and the negotiated link. The MAC
is a Synopsys EQOS, the same IP the STM32H7 carries, so the core of
the driver moved to a shared `os/drivers/src/dwmac.rs` that both
boards now use, and the platform gained an `eth-mcxn` link so the IP
stack came with it. Three traps are in the README: the PHY interface
selector resetting to MII, both MAC queues resetting disabled, and the
absence of any per-die unique identifier for a MAC address.

**What**: the LAN8741 PHY and a frame on the wire.

**Registers**: `ENET0` at 0x4010_0000 (the DesignWare-style "ENET with
QoS", not the Kinetis ENET; `fsl_enet.c` with descriptor rings), IRQs 139 to 141 (`ETHERNET`, `ETHERNET_PMT`, `ETHERNET_MACLP`, header, within the arch's 150-line table), `ENETRMIICLKSEL` at SYSCON 0x5B0, RMII pins on
port 1 function 9 (SDK example), PHY address 0 (`board.h`,
`fsl_phylan8741.c` for the PHY's registers), the RMII reference clock
from `ENET0_TX_CLK` on P1.4. The tree has an FEC driver (pico) and a
PHY layer (`thyra_drivers::phy`); the MAC here is new.

**Verification**: link up on `cat /dev/eth0`; a ping answered from the
kernel's stack, if the tree's network layer is on this board by then;
else a raw frame loopback through the PHY's loopback mode.

## Phase 12: USB

**What**: a USB serial console on the Type-C port.

**Registers**: `USB1` high-speed at 0x4010_B000 with the on-chip PHY at 0x4010_A000 (`USB1_HS_IRQn` 67, `USB1_HS_PHY_IRQn` 66; the PHY calibration constants
`BOARD_USB_PHY_D_CAL` 0x04 and `TXCAL45DP/DM` 0x07 are in `board.h`),
`USB0` full-speed at 0x400D_D000 (IRQ 50, the LPC IP). The full-speed block is the LPC
one the LPC roadmap planned and never reached; the high-speed one is
the i.MX RT's (`fsl_usb`, EHCI-like device controller). Start with
full-speed if the FS pins reach a connector (board page lists HS
Type-C only; bet: FS is not connected, settled by the schematic).

**Verification**: the host enumerates a CDC ACM device and the shell
answers on it.

## Phase 13: CAN (classic frames done 2026-09-16)

**What**: CAN FD frames through the TJA1152.

Done and verified: `thyra_drivers::mcxn::flexcan` brings CAN0 up at a
chosen bit rate from FRO_HF (48 MHz, 16 quanta per bit, the sample
point at 81 %), receives every identifier into eight message buffers
by interrupt, and sends from a ninth. Against a CANalyst-II class USB
adapter on the header at 500 kbit/s (`tools/can/canpeer.py`): the
demo image's heartbeat once a second on 0x321, and 200 frames sent on
0x123 all echoed back within 0.2 s (MEASURED). The transceiver passed
frames in its default state, as bet; the board example for this part
does not configure it either. Register facts from the device header
(`MCXN947_cm33_core0.h`: base, IRQ 62, the clock selector at 0x5A0
with 3 = FRO_HF, `AHBCLKCTRL2` bit 14, 32 buffers with FD) and the
example's pin table (P1.10 and P1.11 on function 11). The `can` shell
command (up, send, recv, stat, listen, rd) sends too: a frame typed
at the shell arrived at the adapter as typed. Two things remain: FD frames (the block has
them; the adapter at hand is classic only, so a second FD node is
needed to prove them) and a `/dev/can0`.

Two facts about that adapter: python-can's `canalystii` backend numbers
the socket labelled CAN1 as channel 0, and it pads every frame's data to
8 bytes, so the DLC is the truth.

**Registers**: `CAN0` at 0x400D_4000, IRQ 62, pins P1.10/P1.11 (SDK
flexcan examples; the mux number is in the example's pin_mux.c
structure, not in its comments: read it there). This is the FlexCAN
with FD (`fsl_flexcan.c`): message buffers in RAM, not the XMC's list
panel. The TJA1152 needs its standby line released and, being a
secure transceiver, may need configuration over the bus (its data
sheet; bet: it passes frames in its default state).

**Verification**: internal loopback first (`FLEXCAN` has one), then a
frame to a second CAN node on the header.

## Phase 14: the second core (done 2026-09-09)

Done and verified: core 1 boots its own kernel from the second flash
block, released through `CPBOOT` and `CPUCTRL` with the LPC's
sequence and polarity; its console comes through the SRAMX ring,
`lscore` shows both cores answering the probe, `ps` both thread
tables, `prime` runs on its worker over the mailbox doorbell (NVIC
54), `connect` opens its shell, `core stop`/`core start` cycle it, and
the suite stays 72/72 on core 0 with it alive (context switch 37 us,
IRQ latency 6 us). Core 1 is soft-float without DSP, as NXP builds
it. The RAM split is 224 KiB for core 0, 160 KiB for core 1 and RAMH
left out: that block bus-faults on this unit (the README's RAMH
trap), and core 1's stack on top of it reset the part on the first
push. NXP's split at 0xC0000 is too small for an unoptimised peer.
SEMA42 and the per-core SysTick selector were not needed: the tick
runs from the processor clock on both cores.

**What**: core 1 as the AMP peer, as the LPC does it.

**Registers**: `CPUCTRL` at SYSCON 0x800 (reads 0x28 on silicon: core
1 clocked and held in reset, same polarity trap as the LPC),
`CPBOOT` at 0x804, `MAILBOX` at 0x400B_2000 (IRQ 54), `SEMA42_0` at 0x400B_1000 for cross-core locks (SDK dual-core examples). Whether core 1 has an FPU is a header question (`__FPU_PRESENT` in the core 1 header; the DS block diagram shows two M33 cores and says nothing more). NXP's linker puts core 1's image at flash 0xC0000 and its RAM
at 0x2004_E000; the tree keeps that split. The MCX N has two SysTicks
and per-core `SYSTICKCLKSEL0/1` (header), so core 1's tick needs its
own selector.

**Verification**: `lscore` shows both cores running, `connect` opens
core 1's shell, the mailbox rings both ways, the suite's SMP cases
stay green (they run single-core today).

## Phase 15: low power

**What**: sleep, deep sleep and power-down with a wake source.

**Registers**: `CMC0` at 0x4004_8000 (the Kinetis clock and mode
controller: `PMCTRL`, `CKCTRL`, `SRAMDIS`, header), `SPC0` for the
regulators and the low-power voltage config (`LP_CFG`, header;
AN14185), `VBAT0` at 0x4005_9000 for the always-on domain (IRQ 99), `WUU0` at 0x4004_6000 for wake-up pins (header). NXP's `syspm` example and the power manager component are
the sequence source. The datasheet's figures (DS Table "power
consumption": deep sleep 170 uA with full retention) are the target.

**Verification**: current on the board's measurement header in each
mode, if the board exposes one; wake from the button and from LPTMR.

## Phase 16: flash, boot and in-field programming

**What**: the internal flash as a run-time store, and the ISP paths.

**Registers**: `FMU0` at 0x4004_3000 (the Kinetis flash memory unit:
`FSTAT`, `FCCOB[8]`, commands by number; the SDK's `romapi` example
uses the ROM's `FLASH_*` API instead, AN14460 for ISP). The LPC's
lesson applies twice over: the ROM API borrows RAM the kernel owns,
and ECC flash (DS: the flash has ECC) makes an erased page read as an
ECC error rather than 0xFF. Program the FMU directly, phrase-aligned
(16 bytes), and treat "erased" as a state the driver tracks, not one
it reads.

**Verification**: erase and program the block above core 1's image,
read back through AHB, a littlefs volume there surviving `reboot`.

## Phase 17: security, last and deliberately

**What**: the EdgeLock subsystem (ELS: TRNG, SHA-2, AES, key store),
the PKC accelerator, the PUF, the tamper controller, and secure boot.

**Registers**: `ELS` (IRQ 73), `PKC` (IRQ 74), `PUF` (IRQ 75), `ITRC0` at 0x4002_6000 (IRQ 132), `GDET0/1`, `TDET0` (header; AN14148 for secure boot,
AN14361 and AN14407 for signing and attestation). The ELS is a command
engine with its own key slots (`fsl_els.c`, the `els_pkc_examples`
tree); random numbers and hashes for `/dev/rng` and `sha256` come from
it, which is why phase 7 left them out. Secure boot changes the image
format and is the one phase that can make the board unbootable from
this tree; it comes last, on a spare board.

**Verification**: `cat /dev/rng` changes between reads and passes the
suite's byte-frequency check; `sha256` matches the host; secure boot
only after a documented recovery path (ISP over the MCU-Link) has been
exercised.

## Phase 18: the rest of the part (PowerQUAD scalar engine and the NPU, 2026-09-09)

NPU status (2026-09-16): a native driver replays the compiler's
sequencer programs of any length, proven identical to the vendor
runtime on the block; completion by interrupt (line 97, mode word bit
0); the demo in `docs/plan-npu-demo.md` classifies a vibration stream
with it. What remains is the block's own sequencer mode (one interrupt
per program instead of per job), whose bytecode base register is the
open bet in `docs/MCXN947/npu-register-recipe.md`.

The PowerQUAD's scalar engine is done: `/dev/pq0` over `/sys/dsp@400bf000`,
with square root, reciprocal, reciprocal square root, logarithm, both
exponentials, sine, cosine and division as coprocessor instructions on
CP0, and `pq` checking all nine against exact binary32 values. 12
cycles per square root in release (MEASURED). The driver is shared
(`os/drivers/src/powerquad.rs`) because the LPC55S69 has the same
block; that board's base address wants confirming from its header
before it is wired there. The matrix engine is written too (`pqmat`), on the finding that this
part's block takes over no memory: NXP's default workspace base is the
standard trace region here, so the workspace is lent by the caller.
Enabling the engines goes through the kernel's region table (ADR
0005), so a part that does alias a bank declares it and is refused if
anything else operates there. The transform and filter engines are
the same shape and are next.

The eIQ Neutron N1-16 is in `/dev` as `npu0` on `/sys/npu@400be000`:
its clock gate (`AHBCLKCTRL3` bit 21), its reset (`PRESETCTRL3` bit
21) and its interrupt (97), with `npu [on|off]` moving the pair and
`cat` reading it back. The ROM hands the block over clock gated and
out of reset (MEASURED).

What the reference manual added on 2026-09-15: the block sits at
0x400B_E000, AHB slot 30, one 4 KiB window below the PowerQUAD (memory
map, chapter 2); it is a bus master on two ports, an "operand" port
sharing master 7 with the PowerQUAD and a "data" port as master 11,
with the priority fields `PRI_NPU_PQ` and `PRI_NPU_D` in SYSCON
(bus matrix table and the SYSCON chapter); and it is clocked straight
from `system_clk` (section 33.3.17). Chapter 20 gives the operator
list, the data types, the rescale formula (a 10-bit scale and a 6-bit
downshift on a 32-bit accumulator), the padding, stride and kernel
limits, and the weight codebook, then says in 20.4 that the block
"does not have any user-configurable registers". That sentence is
what NXP chose to publish, not what the silicon has: NXP's runtime for
this chip, in their public eIQ middleware repository
(`neutron/mcxn/libNeutronFirmware.a`, a Cortex-M33 archive), is one
object file per operator plus an interpreter for the converter's
microcode, and its own diagnostic strings name the registers it
programs (CTRL, FORMAT, LENGTH, BATCH, WEIGHTBASE, WEIGHTCTRL,
BIASBASE, SCALEBASE, SHIFTBASE, CIRCADDR, DEQUANT, FLUSH, RESCTRL,
RES_X, RES_Y, RELUCTRL, the CANVAS set and a CODEBOOK table). So the
N1-16 has no controller and no firmware of its own; the M33 is its
controller, and a driver is a matter of learning about two dozen
register offsets and their bit layouts.

The road there, in order, each step a proof on this board:

1. **The number to beat, and the map.** `conv8` runs one INT8
   convolution layer (16 by 16 by 8 in, 16 filters of 3 by 3) on the
   M33 through `thyra-nn`, the plain-Rust reference layer with the
   manual's rescale, and prints the time beside the accelerator's
   bound of 16 MACs per cycle. `npu scan` reads all 1024 words of the
   window through the arch's fault-tolerant probe (`probe_read32`,
   which lands a faulting thread back at the probe instead of killing
   it) and prints what answers; `npu rd` and `npu wr` poke single
   words.

   Run on 2026-09-15 (release image), and every line below is
   MEASURED. All 1024 words answer, clocked, gated or in reset; there
   is no bus fault anywhere in the window, and in reset every word
   reads zero. The register file is 1 KiB, mirrored once at +0x400;
   +0x800 to +0xfff reads zero and ignores writes. `npu mask` (write
   all ones, read, write zero, read, restore) finds 43 live words:

   | offset | bits that take a write | what it looks like |
   |---|---|---|
   | +000 | none; reads 0 after reset, 0x80000003 after a job | status: bit 31 and two flags |
   | +004 | all but bit 23 | |
   | +008 to +018 | all 32 | five words: base addresses, in all likelihood |
   | +01c | 18 | a length |
   | +020 | all but 6 and 7; 4 and 5 read 1 always | reads 0x30 out of reset |
   | +024 | 16 | |
   | +028 | 0x601f0f0f | four packed fields |
   | +02c, +030 | all 32 | |
   | +03c | 2 | |
   | +040 | 0xf3 | |
   | +044 | 8 | |
   | +048, +050 to +058 | all 32 | |
   | +04c | all 32 | **the kick**: writing it starts a job (`npu trigger`) |
   | +060 to +09c | all 32, sixteen words | 64 bytes: the codebook's size |
   | +0d0, +0d8 | all 32 | |
   | +0d4 | all 32 | a job leaves 0x301 in it |
   | +100 | bits 2 to 31 | a word-aligned address |
   | +180 | all 32 | |
   | +3fc | none | identity, 0x21040733 |

   `conv8` on the M33 in release: 54,500 us for the 294,912 MACs, 27
   cycles each, with the input and the weights read from flash, where
   the image keeps them (MEASURED twice, 54,526 and 54,488 us). The
   same layer with both in RAM took 37,004 us, 18 cycles each, with
   the same output fold, so fetching operands from flash costs this
   core about nine cycles per multiply-accumulate. Against the block's
   18,432 cycles the ratio to beat is about 450 from flash and 300 from
   RAM; the M33 loop is the plain reference, not a tuned kernel.
1b. **The register recipe, from the vendor's compiler (2026-09-15).**
   NXP's eIQ Neutron SDK 3.2.3 ships `neutron-compiler`, whose
   sequencer mode prints the exact `(register, value)` writes the
   hardware performs for a layer. Run through Docker
   (`tools/neutron/`), converting a known 3x3 conv for target
   `mcxn94x` (internal `n010c`, 4x4 MACs), it emitted the full
   convolution recipe: FORMAT, LENGTH, WEIGHTBASE, BIASBASE,
   SCALEBASE, SHIFTBASE, DEQUANT, BATCH, RES_X/Y, the CANVAS set,
   DATABASE, RESBASE, and register 0 as the kick (write 7). The
   control registers' logical indices equal the board's byte offsets
   over four, confirmed against `npu mask`; the base and canvas
   registers are a sequencer-side bank. Full table and the two
   execution models (M33-interpreted microcode versus hardware
   sequencer) in
   [docs/MCXN947/npu-register-recipe.md](../../docs/MCXN947/npu-register-recipe.md).
   This replaces the need to decompile NXP's runtime.
1c. **The NPU runs, through NXP's runtime (2026-09-15).** Linking NXP's
   version-matched `libNeutronFirmware.a` and `libNeutronDriver.a` (SDK
   `target/mcxn94x/mcxn/`) into a board image behind the `npu-nxp`
   feature, a 16-channel conv ran on the accelerator and matched the
   host golden to 1 LSB (`npunxp`). Cost: +46 KiB flash, +17 KiB RAM,
   the FPU turned on, and ~200 lines of FFI; the archives need only
   memcpy/memset and three stubbed logging calls. Full account and the
   trade against a native driver in
   [docs/MCXN947/npu-nxp-runtime.md](../../docs/MCXN947/npu-nxp-runtime.md).
   This image is also the oracle for the native register map.
2. **The oracle run: DONE (2026-09-16).** `mmio_trace` in the arch
   (the window read-only in the MPU; every store trapped, decoded,
   emulated, logged) recorded NXP's runtime's 159 register writes for
   the convolution and a whole-peripheral-space trace showed it does
   nothing else. The physical map is in the recipe document.
3. **A native driver: DONE for convolution (2026-09-16).**
   `thyra_drivers::mcxn::npu::run_program` replays the compiler's
   program through the map; `npunxp native` computes the 12-job
   convolution with no NXP code on the board and matches the runtime's
   output exactly, in 223 us against the M33's 54,500 us (MEASURED;
   the block's bound is 122 us). Fully connected, pooling and a graph
   runner remain.
4. **The demo, which is the graph runner's reason to exist**: a
   vibration stream over Ethernet, classified on the block, shown on
   the RGB LED, answered back to a host tool that is also the test.
   Planned in [docs/plan-npu-demo.md](../../docs/plan-npu-demo.md),
   with the three things it adds to the OS (datagrams to a task,
   completion by interrupt, a model as a file) and the numbers that
   will judge it.

Everything else the datasheet lists that no phase above needs, with where
its pins reach this board: FlexIO (P4.22/P4.23 on the header, function
6, AN14470), the two SAIs and the PDM interface (P0.16/P0.17, AN14151;
no codec or microphone on the board), the two EMV smart-card
interfaces, the QDC and the event generator (TRIG_IN pins on P1.0 to
P1.2), the SINC filter (P4.12 to P4.15), the PLU (P4.x, SDK example),
the touch pad (TSI0 channel 3 on P1.3, the one on-board device in
this group), the PowerQUAD DSP block, the NPU (AN14132, AN14241) and
the PLC controller. Each is a driver when something on a header needs
it; the touch pad is the only one with a verification on the bare
board.

## The `/dev` this ends with

console, clk, timer0, wdg, rtc, temp (P3T1755), adc, dac, cmp, crc,
rng, qspi0 (and its littlefs), sd0 if the slot exists, eth0, usb0,
can0, flash0, and the peer core's log ring. Roughly the LPC's list
plus the Ethernet, CAN and FlexSPI devices the LPC board lacks, and
minus the accelerometer and codec this board lacks.

## Quick reference

| Block | Base | IRQ | Source |
|---|---|---|---|
| SYSCON | 0x4000_0000 | | header |
| SCG0 | 0x4004_4000 | | header |
| SPC0 | 0x4004_5000 | | header |
| CMC0 | 0x4004_8000 | | header |
| FMU0 | 0x4004_3000 | | header |
| INPUTMUX0 | 0x4000_6000 | | header |
| PORT0 to PORT4 | 0x4011_6000, 0x1000 apart | | header |
| GPIO0 to GPIO4 | 0x4009_6000, 0x2000 apart | 17 to 26, two per port | header |
| PINT0 | 0x4000_4000 | 47 | header |
| LP_FLEXCOMM0 to 3 | 0x4009_2000, 0x1000 apart | 35 to 38 | header |
| LP_FLEXCOMM4 to 9 | 0x400B_4000, 0x1000 apart | 39 to 44 | header |
| CTIMER0 to 4 | 0x4000_C000, 0x1000 apart | 31, 32, 34, 55, 56 | header |
| MRT0 / UTICK0 / OSTIMER0 | 0x4001_3000 / 0x4001_2000 / 0x4004_9000 | 30 / 29 / 57 | header |
| SCT0 | 0x4009_1000 | 33 | header |
| RTC0 / VBAT0 / WUU0 | 0x4004_C000 / 0x4005_9000 / 0x4004_6000 | 52 / 99 / | header |
| LPTMR0, LPTMR1 | 0x4004_A000, 0x4004_B000 | | header |
| FREQME0 | 0x4001_1000 | 71 | header |
| DMA0, DMA1 | 0x4008_0000, 0x400A_0000 | 1 to 16, 77 to 92 | header |
| ADC0, ADC1 | 0x4010_D000, 0x4010_E000 | 45, 46 | header |
| DAC0, DAC1, DAC2 | 0x4010_F000, 0x4011_2000, 0x4011_4000 | | header |
| CMP0 to CMP2 | 0x4005_1000, 0x1000 apart | | header |
| OPAMP0 to 2 | 0x4011_0000, 0x4011_3000, 0x4011_5000 | | header |
| CRC0 | 0x400C_B000 | | header |
| I3C0, I3C1 | 0x4002_1000, 0x4002_2000 | 95, 96 | header |
| FLEXSPI0 | 0x400C_8000 | 58 | header |
| ENET0 | 0x4010_0000 | 139 to 141 | header |
| USDHC0 | 0x4010_9000 | 61 | header |
| CAN0, CAN1 | 0x400D_4000, 0x400D_8000 | 62, 63 | header |
| USB0 FS / USB1 HS / PHY | 0x400D_D000 / 0x4010_B000 / 0x4010_A000 | 50 / 67 / 66 | header |
| SAI0, SAI1 | 0x4010_6000, 0x4010_7000 | 59, 60 | header |
| FLEXIO0 | 0x4010_5000 | | header |
| MAILBOX | 0x400B_2000 | 54 | header |
| CDOG0, CDOG1 | 0x400B_B000, 0x400B_C000 | 93, 94 | header |
| EWM0 | 0x400C_0000 | 100 | header |
| ITRC0 | 0x4002_6000 | 132 | header |
| SEMA42_0 | 0x400B_1000 | | header |
| PWM0, PWM1 | 0x400C_E000, 0x400D_0000 | | header |
| VREF0 | 0x4011_1000 | | header |
| ELS / PKC / PUF | | 73 / 74 / 75 | header |
| WWDT0 | 0x4001_6000 | 152 (above the arch's 150-line table) | header |

Every base and IRQ not listed is in the header; this table holds what
the phases above cite, not the whole map.
