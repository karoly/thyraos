# LPC55S69 driver roadmap

This document plans the drivers and features for the NXP LPC55S69 on the
LPCXpresso55S69 board (LPC55S69-EVK, revision A2). It was written after
reading the documents in `docs/LPC55/`, and every hardware claim below
names the section it came from, so that a later reader can check it
without trusting this file.

## Sources and how to read the claims

The register truth is NXP's user manual UM11126, revision 2.8, cited
below as "UM" with a chapter or section number. The application notes
are cited by number: AN12284 (CoreMark porting, clock setup), AN12324
(PUF and Hash-Crypt), AN12325 and AN13532 (the DC-DC converter),
AN12326 (secure GPIO), AN12351 (dual DMA), AN12458 (USB virtual COM),
AN12949 (flash programming tips), AN13037 (debug authentication),
AN13057 (the crystal capacitor banks), AN13265 (low-power modes and
wake-up), AN14605 (RTC oscillator calibration). Board wiring comes from
NXP's `board.h`, `clock_config.c` and the `multi_peripherals_test`
pin table in the `legacy-mcux-sdk-examples` repository, cited as
"SDK board files"; the user manual never names a board device.

Each claim is one of four kinds, as the repository's writing rules ask:
a verified finding says how it was verified on this board; a vendor
assertion names the document; an inference says what it was inferred
from; a bet says which experiment settles it.

## Where the port stands today

These are verified on the board: the Flexcomm 0 console both ways at
115200 (UM 33), the boot-time clock decode (48 MHz, FRO_HF divided by two, UM
4.5.34 and 4.5.46), the tick against a wall clock, `reboot`, the RGB
LED and the three buttons through GPIO and IOCON (UM 15, 16), and the
platform shell with `/dev` and `/dt`. The drivers are
`thyra_drivers::lpc55::{syscon, iocon, gpio, usart}`.

Two facts about the running image matter for everything below:

- The image is a type 0 (plain) image whose header bit 14 is zero,
  which the boot ROM treats as "TrustZone enabled image" and therefore
  enters in the secure state without touching any TrustZone register
  (UM 7.5.3.1.2). Secure checking in the AHB secure controller is
  disabled at reset (UM 46, Table 950), so the non-secure aliases the
  drivers use (0x4xxx_xxxx, 0x2xxx_xxxx) work. Nothing in the roadmap
  changes that; a later secure-boot phase would.
- Every peripheral is unclocked at reset, and most clock selectors
  reset to 7, "no clock" (UM 4.5.26, 4.5.37, 4.5.41, Tables 67 to 71).
  Several dividers reset with their HALT bit set (UM 4.5.46 to 4.5.59).
  A driver that forgets either sees a peripheral that reads zero or
  a bus that hangs (the RNG halts the bus when unclocked, UM 47.15.8).
  Each driver therefore enables its AHB clock, selects and un-halts its
  functional clock, and releases its reset, in that order.

## Board wiring (SDK board files unless noted)

| Function | Wiring | Source |
|---|---|---|
| Console | Flexcomm 0 as USART, TX P0.30, RX P0.29, via the LPC-Link2 VCP | verified |
| Accelerometer | Flexcomm 4 as I2C, SCL P1.20, SDA P1.21, 12 MHz FRO clock; NXP's example probes addresses 0x1C to 0x1F and expects an MMA8652 (WHO_AM_I 0x4A) family part | SDK board files |
| Audio codec | WM8904 on Flexcomm 4 I2C; I2S on Flexcomm 6 (data P1.13, SCK P0.10, WS P1.16) and Flexcomm 7 (data P0.20, SCK P0.21, WS P0.19); MCLK out on P1.31 | SDK board files |
| SD card | SDIF: CLK P0.7, CMD P0.8, D0 P0.24, D1 P0.25, D2 P0.31, D3 P1.0, card detect P0.17, power enable P0.9, write protect P0.15, clocked from the main clock | SDK board files |
| USB | NXP's device examples on this board select the high-speed controller (USB1); which connector is wired to which controller is not stated in any document here and must be read from the schematic | SDK board files |
| Crystals | 16 MHz on XTAL32M (`BOARD_XTAL0_CLK_HZ`), a 32.768 kHz crystal with 12.5 pF load on XTAL32K | SDK board files; AN13057 |
| RGB LED | red P1.6, green P1.7, blue P1.4, active-low | verified |
| Buttons | SW3 P1.9, SW2 P1.18, SW1 P0.5, active-low; SW1 is also the ISP0 boot pin | verified; UM 6.3 |
| ADC input | NXP's ADC example samples ADC0_0 on P0.23 | SDK board files |
| Debug | SWD on P0.11 and P0.12, the on-board LPC-Link2 speaks CMSIS-DAP | UM 50.3; verified |

## Principles for this port

1. A driver is done when a shell command or a `/dev` entry proves it on
   the board, as on every other board in the tree. The proof is named
   in each phase below, before the work starts.
2. Facts come from UM11126 and the CMSIS header, never from memory.
   Where the manual contradicts itself the roadmap says so and names
   the experiment that settles it.
3. The first thing each phase does is read the chip revision. Revision
   0A and 1B differ in the maximum clock (100 against 150 MHz, UM
   4.4.1), the ADC temperature constants (UM 38.7.6), the RNG read
   procedure (UM 47.15.6) and the analog-switch polarity of eight pins
   (UM Table 337). NXP's examples use `Chip_GetVersion()`; the roadmap's
   first task is to find which SYSCON word carries it and print it in
   the boot banner.
4. The image keeps its non-secure aliases and its plain type 0 header
   until the security phase, which is last.

## Phase 1: the clock tree, from 48 to 96 to 150 MHz (done 2026-09-08)

The goal is to run the core at its rated speed with a clock model the
kernel can trust, then expose it as `/dev/clk`.

What happened: the board runs at 150 MHz on PLL0 from the crystal, the
frequency meter reads the main clock at 150.002 MHz against that
crystal, `uptime` agrees with a wall clock to 0.01 % over a minute, and
the suite passes 72 of 72 at the default 1.05 V, which settles the bet
below in the roadmap's favour for this unit; a long soak is still the
honest test of it. Flash prefetch is on (12 % on the context switch).
The 1 MHz FRO reads nothing on the meter until the watchdog phase
un-halts its divider. The suite run also found two arch bugs in the
ARMv8-M stack guard, recorded in the README.

Facts. The main clock is chosen by MAINCLKSELA (0 FRO 12 MHz, 1 clk_in,
2 FRO 1 MHz, 3 FRO_HF) and MAINCLKSELB (0 the A choice, 1 PLL0, 2 PLL1,
3 the 32 kHz oscillator); both are synchronous switches, so the clock
being left and the one being entered must both run (UM 4.5.34, 4.5.35).
FRO_HF is 96 MHz and needs FRO192M_CTRL.ENA_96MHZCLK (UM 11.5.4); bit 15
of that register must stay set or flash stops working (UM 11.5.4). Flash
wait states live in FMCCR.FLASHTIM: 8 up to 100 MHz, 0xB up to 150 MHz
(UM Table 113). The manual requires POWER_SetVoltageForFreq before any
frequency change (UM 4.4.1, 14.4) and gives the DC-DC bands: 1.0 to
1.075 V up to 100 MHz, 1.025 to 1.15 V to 130 MHz, 1.05 to 1.2 V to
150 MHz, with 1.05 V as the revision 1B default (UM Table 316, 4.5.61).
That routine is in NXP's closed power library, not in ROM (UM 14.1; the
ROM API table at 0x1301_10F0 has no such entry, UM 9.3.1), and the
DCDC0 register that sets the voltage carries a "should not be changed"
note (UM 13.4.3).

PLL0 for 150 MHz, from NXP's `clock_config.c` for this board: input
clk_in from the 16 MHz crystal, N = 8, M = 150, P = 1, SELI = 53, SELP =
31, so Fcco = 300 MHz, inside the 275 to 550 MHz window (UM 4.6.6.3.1),
and Fout = 150 MHz. M is written through PLL0SSCG1.MDIV_EXT with SEL_EXT
set, because PLL0 has no MDEC register (UM Table 126). The crystal needs
PDRUNCFG0 bits XTAL32M and LDOXO32M cleared, XO32M_CTRL bit 24 set,
XO32M_STATUS.XO_READY polled, and CLOCK_CTRL.CLKIN_ENA set (UM 11.5.7,
11.5.8, 4.5.75). PLL setup order is: disconnect consumers, select input,
program dividers, wait for LOCK, set AHBCLKDIV, connect (UM 4.6.6.5.2).
The manual references a "PLL lock bit errata" without giving its text
(UM 4.5.69.1.2); the fallback is the 6 ms wait it offers (UM 4.6.6.2.1).

The steps are these, each gated on the board:

1. Print the chip revision and the FRO trims in the banner.
2. Run at 96 MHz on FRO_HF with AHBCLKDIV = 0: set FLASHTIM = 8 first,
   then switch. No voltage change is needed because the default 1.05 V
   is inside the band for 100 MHz and below (UM Table 316). The proof is
   `uptime` against a wall clock and the kernel's measured core clock in
   `lscore`, both of which caught the 48 MHz surprise once already.
3. Bring up the 16 MHz crystal and PLL0 at 150 MHz with the values
   above, on revision 1B silicon only. The bet: the default 1.05 V is
   the lowest value of the 131 to 150 MHz band, so the part may run at
   150 MHz without touching DCDC0. The experiment is a night of the
   kernel's self tests at 150 MHz. If it is not stable, the second
   experiment is to read DCDC0 and LDOPMU from an NXP 150 MHz image
   through the debug port and write the same values, which is what the
   closed library must be doing.
4. Move the console and every later peripheral clock choice into the
   device tree (`clock-frequency` already carries the console's).
5. `/dev/clk` prints every selector and divider decoded, the PLL state,
   and the measured core clock against the 32 kHz oscillator.

## Phase 2: timebases, watchdog and calendar (done 2026-09-08)

The goal is the set of `/dev` entries every other board has: a
microsecond timebase, a watchdog with a bite test, a calendar.

What happened: `timer0`, `wdt0` and `rtc0` are in `/dev` with `wdg`
and `date` as their verbs, all three verified on the board as the
README records. The RTC adopted the crystal at the first look
(`STATUSCLK.XTAL32KOK` was already set by then) and the count survived
both a system reset and the watchdog's. The OS event timer is left for
the low-power phase as planned.

There are five CTIMER instances, CTIMER0 at 0x4000_8000, gated by
AHBCLKCTRL1 bits 26, 27, 22 and AHBCLKCTRL2 bits 21, 22, with the
functional clock from CTIMERCLKSELn (0 main, 1 PLL0, 3 FRO 96 MHz, 4 FRO 1 MHz, reset 7 no
clock) (UM Table 538, Tables 55 to 57, 67 to 71). The counter is 32 bits
and wraps silently; the prescaler PR divides by PR + 1 (UM 24.6.3,
24.6.5). CTIMER0 on FRO 96 MHz with PR = 95 gives a 1 MHz count that
never wraps within 71 minutes, which removes the 16-bit extension the
XMC driver needs. The proof is `cat /dev/timer0` measuring itself
against the tick, as the XMC does.

The WWDT sits at 0x4000_C000 behind AHBCLKCTRL0 bit 22 and counts FRO
1 MHz through WDTCLKDIV (un-halt bit 30) divided by four, accurate to
15 % (UM 29.2, Table 105). The feed is 0xAA then 0x55 with interrupts
disabled, because any other access to the block between the two bytes
resets the part (UM 29.6.3). WDEN, WDRESET and WDPROTECT cannot be
cleared by software (UM Table 581). The reset cause is PMC AOREG1 bit 8
(UM 13.4.13). The proof is `wdg <s>` then `wdg bite` with the cause
printed after the reboot, as on the XMC.

The RTC sits at 0x4002_C000 behind AHBCLKCTRL0 bit 23 on IRQ 29.
CTRL.SWRESET is
set at reset and must be cleared alone before any other write; COUNT is
writable only while RTC_EN is clear; the 1 kHz wake counter is enabled
after RTC_EN (UM 27.3, 27.6.3, Table 569). The oscillator is FRO32K by
default and the 32 kHz crystal by PMC RTCOSC32K.SEL = 1 after clearing
PDRUNCFG0.XTAL32K and waiting for STATUSCLK.XTAL32KOK (UM 13.4.15,
13.4.12). GPREG0 to 7 survive deep power-down (UM 27.4.4). AN14605
calibrates the 1 Hz output through RTCOSC32K.CLK1HZDIV in 30.5 ppm
steps after a UPDATEREQ handshake. The proof is `date` surviving
`reboot`, first on FRO32K, then on the crystal, then `/dev/rtc0`
reporting drift against `ntp` once the network exists on another board
this one is next to.

OS event timer at 0x4002_D000 is a 42-bit gray-code counter that keeps
running in every low-power mode (UM 30.3, Table 323); it is the
tickless idle timer for Phase 9 and is left until then. UTICK and MRT
are noted (UM 25, 26) and not planned.

SysTick calibration is unknown on this part because CPU0NSTCKCAL resets
to zero (UM Table 42), which is why the kernel keeps arming it from the
decoded clock.

## Phase 3: button interrupts through PINT (done 2026-09-08)

The goal is `Button::wait_press` parking the task instead of polling,
through the `WaitEdge` trait the DISCO already uses over EXTI.

What happened: `thyra_drivers::lpc55::pint` hands out its eight
channels on first use, and the GPIO `Input` parks on its channel's
semaphore. `pinttest` proves the routing and the wake-up without a
finger by watching the pad of an LED the command toggles itself;
`button <id> wait` is the same path under a real press.

PINT sits at 0x4000_4000 behind AHBCLKCTRL0 bit 18; INPUTMUX at
0x5000_6000 needs AHBCLKCTRL0 bit 11 while PINTSELn is written, and its clock may
be gated again afterwards (UM Table 394, 18.3). PINTSELn takes port
times 32 plus pin, so SW3 is 41, SW2 is 50 and SW1 is 5 (UM 18.6.3).
Edge mode is ISEL = 0 with IENR and IENF for the two edges; RISE and
FALL latch and clear on write-one; IST clears both latches for an edge
pin but inverts the level for a level pin, so a driver clears only the
bits it owns (UM 19.6.1 to 19.6.10). The IRQs are 4 to 7 and 32 to 35
(UM Table 8). PINT wakes the part from deep sleep but not from
power-down (UM Table 323). The proof is `hal-demo`'s button task on
this board and `button` reporting a press that happened while the shell
was idle.

## Phase 4: PWM and the breathing LED (done 2026-09-08)

The goal is the `breathe` demo from the XMC on this board, and a
`/dev/pwm0`.

What happened: CTIMER2 drives the red LED, `pwm0` is in `/dev` with
`pwm` as its verb, `hal-demo` breathes and toggles green on SW3, and
the eye confirmed a smooth fade with no dark-end flashes, which also
settles the WFI question: the CTIMER keeps counting while the core
sleeps. The blue LED through the SCT is not done and not needed.

The pin table (UM Table 340) says that P1.6 (red) is CT2MAT1 on
function 3, P1.7 (green) is CT2MAT2 on function 3, P1.4 (blue) is
CT2MAT1 on function 3 as well, and also SCT0_OUT0 on function 4. An
output function selected on two pins drives both (UM 15.4.2). So
CTIMER2 can give red and green independent duties with MR3 as the
period, and the blue LED needs the SCT. CTIMER PWM: PWMC enables a
channel, the output goes low at counter reset and high at its match,
MR3 carries the period with MR3R set, a match of zero is always high
and a match at or above the period is always low (UM 24.7.1, Table
550). The SCT recipe is CONFIG.UNIFY with AUTOLIMIT, MATCH0 as period,
MATCH1 as duty, one event on match 1 clearing OUT0 and the limit
setting it (UM 23.6, Table 536).

The XMC lesson applies here in reverse: the manual says sleep stops only
the CPU clock (UM 13.3.3), so the CTIMER should keep running while the
kernel idles in WFI. That is a vendor assertion, and the proof is the
same A/B the XMC needed, a static 1 % duty watched by eye with the
shell idle. The demo goes on red through CTIMER2, and `/dev/pwm0`
reads the live registers rather than a stored value.

## Phase 5: I2C and the accelerometer (done 2026-09-08)

The goal is `i2cscan` finding the accelerometer and `/dev/accel0`
printing WHO_AM_I and a reading.

What happened: both, on the first flash. The bus also shows the WM8904
codec at 0x1A, which is the audio phase's control port when that day
comes. The part is an MMA8652 at 0x1D, as NXP's WHO_AM_I table
suggested, and the tree now carries the bus as `i2c@4008a000` with its
two pins exported.

Flexcomm 4 sits at 0x4008_A000 behind AHBCLKCTRL1 bit 15, takes its
functional clock from FCCLKSEL4 = 2 for FRO 12 MHz, and becomes an I2C
with PSELID = 3 (UM Table 596, 4.5.18,
4.5.41, 31.7.1). The master state machine is MSTPENDING then MSTSTATE:
write MSTDAT and MSTSTART, continue with MSTCONTINUE, end with MSTSTOP,
and MSTCTL is always written whole (UM 32.4.1, 32.6.9, Table 609).
Timing is CLKDIV then MSTTIME with multipliers of two to nine on each
phase; the manual's 400 kHz table wants the divided clock at or below
2 MHz and gives no 100 kHz row (UM 32.7.2.1, Table 626). Only P0.13 and
P0.14 are true open-drain I2C pads and they belong to Flexcomm 1; the
accelerometer pins on Flexcomm 4 use the ordinary OD bit (UM 15.4.2.8,
15.4.2.9), which is what NXP's own board does. The device address is
found by probing 0x1C to 0x1F as NXP's example does; the part fitted is
inferred from the example's WHO_AM_I table and confirmed on the bus.

## Phase 6: the small blocks: CRC, RNG, hash, ADC and temperature (done 2026-09-08)

Each of these is one file and one proof, and together they give this
board the same bench the DISCO and the XMC have.

What happened: all five are in `/dev` and verified, as the README
records. Two things the documents did not say: the CRC engine's
CRC-32 mode is the reflected IEEE variant, so the cross-board vector
needs the plain polynomial mode with words fed high byte first; and
the RNG's counter mode must be set to free running, which the manual's
start-up never mentions. The 6 MHz limit for the temperature sensor is
kept by clocking the ADC at 96 MHz / 16 for that reading.

The CRC engine sits at 0x4009_5000 behind AHBCLKCTRL0 bit 21 and has
the three standard setups the manual lists (CCITT MODE 0 seed 0xFFFF, CRC-16 MODE 0x15
seed 0, CRC-32 MODE 0x36 seed 0xFFFF_FFFF) (UM 45.7). The proof is the
existing `crc` command's comparison against the software table.

The RNG sits at 0x4003_A000 behind AHBCLKCTRL2 bit 13 and
PDRUNCFG0.PDEN_RNG, and on revision 1B needs a start-up that sets COUNTER_CFG.CLOCK_SEL = 4 and
ONLINE_TEST_CFG.ACTIVATE and waits for the chi-squared test, then reads
only when COUNTER_VAL.REFRESH_CNT is 31 (UM 47.15.5, 47.15.6). The
proof is the kernel's entropy source reporting itself in `/dev/rng0`
and a run-length sanity check, as the DISCO does.

Hash-Crypt sits at 0x400A_4000 behind AHBCLKCTRL2 bit 18; SHA-256 uses
CTRL MODE 2 and NEW_HASH, data through INDATA and its aliases or the AHB
master mode with MEMADDR and MEMCTRL, result in DIGEST0 to 7, padding
by the caller (UM 47.13.3, 47.14.6, 47.14.7). The proof is a `sha256`
command against a known vector.

The ADC sits at 0x400A_0000 behind AHBCLKCTRL0 bit 27, ADCCLKSEL and
ADCCLKDIV (un-halt), and needs PDRUNCFG0.AUXBIAS cleared and ANACTRL
AUX_BIAS.VREF1VENABLE set, at a clock of at most 24 MHz (UM Table 713, 38.3, Table 737). Start-up needs
PWREN clear with PUDLY set, then calibration through CALOFS and CAL_REQ
with the gain written back into GCR (UM 38.7.1.1, 38.7.5.3). The
temperature sensor is channel 26 in differential mode at 6 MHz or
below with the revision-specific constants, and the manual's own error
is 4 degrees (UM 38.7.6). VDDA is channel 12 and the bandgap channel 13
(UM Table 712). Analog pins need DIGIMODE clear and ASW set on revision
1B, and ASW clear on eight named pins of revision 0A (UM 15.4.2.5,
Table 337). The proofs are `/dev/temp0` and `adc 0` on P0.23.

The analog comparator and the PLU are noted (UM 39, 37) and not
planned. The PowerQuad now has a driver, written for the MCXN947's
copy of the same block (`os/drivers/src/powerquad.rs`): its scalar
engine is coprocessor instructions on CP0 and needs no memory, so it
would come here for the cost of confirming this part's base address
and that `CPACR` behaves the same. Its vector engines are the part
that claims all of SRAM4 when enabled (UM 48.5), which the linker
script must know if they are ever used.

## Phase 7: DMA (memory to memory done 2026-09-08)

The goal is `dmatest` (memory to memory) and then the console's
transmit path through DMA, which is what makes a large `cat` cheap.

What happened: `dma0` is in `/dev` and `dmatest` moves 4 KiB of flash
into RAM on channel 0 and verifies it, 125 us for the move. The
peripheral-paced path (the console's transmit through Flexcomm 0's
request line 5) is not done; it joins when a consumer needs it.

DMA0 sits at 0x4008_2000 behind AHBCLKCTRL0 bit 20 on IRQ 1 with 23
channels; the
channel descriptor table is 512-byte aligned, 16 bytes per channel;
addresses in descriptors are end addresses; XFERCOUNT is at most 1024
per descriptor (UM 21.3, 21.5.2, 21.6.3, 21.6.18). Flexcomm 0 requests
are channels 4 (RX) and 5 (TX), the HS SPI 2 and 3 (UM Table 413). A
request-paced channel still needs one trigger to start, and a
peripheral side must not increment (UM 21.3; AN12351). DMA1 is the one
the ROM can make secure and is left alone (UM 21.3; AN12351). SPI over
DMA needs EOT on the last word, by a linked final descriptor or a
32-bit write that carries the control bits (UM 34.7.6.1).

## Phase 8: SPI and a bus device (bus done 2026-09-08; device awaits hardware)

The goal is the shared `spinor` device layer proving a JEDEC id, as the
DISCO and the XMC do.

What happened: the bus is done and proven by counting its clock edges
with PINT (`spitest`), and `flash0` is wired through the NOR layer and
reports that nothing answers, which is correct on the bare board. The
JEDEC proof waits for a flash on the header, and for the schematic to
say which header P1.2, P0.26, P1.3 and P1.1 reach.

The bus is the high-speed SPI, Flexcomm 8, which sits at 0x4009_F000
behind AHBCLKCTRL2 bit 28 and HSLSPICLKSEL on IRQ 59 and runs up to
50 MHz as a master (UM
2.1, 34.3, 4.5.42). The boot ROM's SPI recovery pins name the header
signals: P1.2, P1.1, P1.3 and P0.26 (UM Table 176). Chip select is
carried in every FIFOWR word through TXSSELn_N and EOT; there is no
documented GPIO chip-select mode (UM 34.7.5). The `spinor` layer frames
its transactions with a GPIO chip select, so the driver either drives a
GPIO and leaves the hardware selects unasserted, or the layer learns to
pass EOT. Which header the four pins reach on the board is not in the
documents and is the first thing to read from the schematic. A flash
board on that header is the bench device.

## Phase 9: the SD card (done 2026-09-08)

The goal is `sdinfo`, `sdread` and a read-only FAT mount from the slot.

What happened: `sd0` identifies the card and `mount sd0` mounts it
(exFAT on the card that was in the slot), with the CPU moving the data
through the FIFO; the internal DMA and the 4-bit bus are left for when
throughput matters. The clock-phase trap is in the README.

The SDIF sits at 0x4009_B000 behind AHBCLKCTRL2 bit 3 and takes its
clock from SDIOCLKSEL and SDIOCLKDIV (un-halt), at most 50 MHz (UM
22.3). The
init sequence is RINTSTS cleared, INTMASK set, 400 kHz, then CMD0,
CMD8, ACMD41, CMD2, CMD3 with the CMD register's START_CMD bit and the
RINTSTS response-error bits after each (UM 22.8.2.1, 22.8.2.4). Data
moves through the internal DMA with 16-byte descriptors, 4 KB buffers,
32-bit aligned (UM 22.8.3). Card detect reads low for present and P0.9
enables the slot's power (UM 22.6.20; SDK board files). The kernel's
`sd` and FAT layers are already proven on two other boards, so the
work is the host driver alone.

## Phase 10: the second core (done as a peer, 2026-09-08)

The goal is the two Cortex-M33 cores both scheduling, the way the two
A7s of the Pico do.

What happened: the fallback, not the bet. The manual is silent on a
cross-core exclusive monitor and NXP's examples share nothing through
atomics, so core 1 runs its own kernel image the way the DISCO's M4
does, with the mailbox as the doorbell and a ring in SRAMX as its
console. `lscore`, `ps`, `prime` and `connect` all reach it. Two
lessons are in the README: the manual's CPUCTRL bit polarity is the
opposite of what starts the core, and the board now builds in release
so that two kernels fit the flash. SMP stays open for a day when the
exclusive-monitor question is settled on silicon.

CPU1 is held in reset until CPU0 writes CPBOOT with a 128-byte aligned
vector table, whose first two words are CPU1's stack pointer and entry,
and then CPUCTRL with clock and reset released and 0xC0C4 in the upper
half (UM 4.5.71, 4.5.72). CPU1 has no FPU, MPU, TrustZone or SAU (UM
1.2, 1.7), sees the same interrupt lines with its own NVIC (UM 3.2,
4.5.71), and has its own SysTick clock select (UM 4.5.27). Only CPU0 may
call the ROM power API and CPU1 should be asleep before its clock is
gated (UM 4.5.71). The mailbox at 0x4008_B000 gives each core a set and
clear register toward the other and a mutex that reads one when taken;
its IRQ is 31 on both cores (UM 51.6, Table 8).

The two cores share the flash and every SRAM, so this is a symmetric
part, unlike the DISCO. The plan is SMP with one image, which the
kernel already does for armv7-a on the Pico; the missing piece is the
arch crate's SMP support for Cortex-M, where the DISCO's asymmetric
port never needed it. The bet is that the shared-L2 and per-core clock
lessons from the Pico transfer; the experiment is `lscore` showing two
cores and the suite's SMP tests. An asymmetric peer image over the
mailbox is the fallback if the kernel's Cortex-M SMP takes longer than
the rest of this roadmap.

## Phase 11: low power (assessed 2026-09-08; deep modes not reachable from the documents)

The goal is a measurable idle current with the shell still answering.

What was found: the kernel's idle is already the manual's sleep mode
(WFI, every peripheral running), and it is what the LED demo breathes
through. The deep modes are another matter. The manual's programming
sequence for deep sleep is "call the power API" (13.3.4.2), the wake
sources "must be enabled through the power API" (13.3.4.1), and the
registers that would do it, a sleep-time power configuration and the
wake-enable set, appear in neither the manual nor NXP's header; the
library that holds them ships as a binary. Entering deep sleep from
this tree would therefore mean reproducing an undocumented sequence
from a disassembly, which is a different project. The OS event timer
and PINT wake paths are ready when it happens.

Sleep stops only the CPU clock and every peripheral keeps its
configuration, waking on any enabled interrupt (UM 13.3.3); the kernel's
WFI idle is already that. Deep sleep stops the main clock, the flash
and the FROs unless excluded, keeps only the wake sources in Table 323,
and on exit the core is left on FRO 12 MHz with its clock selection not
restored (UM 13.3.4, 14.4). Power-down additionally saves the CPU state
into SRAMX_2 at 0x0400_6000, which the linker script must keep free,
and reads every GPIO as zero (UM 13.3.5, 14.4.4). Only CPU0 may enter
the deep modes, and no debugger works in any of them (UM 14.3,
13.3.1). AN13265 measured, at 3.3 V and 25 degrees on revision 1B,
0.73 mA in sleep at 12 MHz, 102 microamperes in deep sleep, 4.3 in
power-down and 0.6 in deep power-down, with wake times from 5.6
microseconds to 4.9 milliseconds.

The steps are: tickless idle on the OS event timer, deep sleep with the
button (PINT) and the RTC as wake sources and the clock tree restored
by the kernel afterwards, then a current measurement on the board's
jumper against AN13265's table. The entry sequences the manual gives
are the closed library's, so the register-level sequence is a bet to be
built from PDSLEEPCFG and the SCB deep-sleep bit and settled by the
ammeter.

## Phase 12: a USB serial console

The goal is a second console over the board's USB device connector, so
the shell works without the debug probe.

USB0 is a full-speed device at 0x4008_4000 needing a 48 MHz clock from
USB0CLKSEL and USB0CLKDIV, PDRUNCFG0.USBFSPHY cleared, and a one-time
port mode switch through the host block's PORTMODE register (UM Table
750, 4.5.40, 40.3, 41.7.23). Its endpoint list is 256-byte aligned and
its buffers sit in a 4 MB window named by DATABUFSTART (UM 40.7.3,
40.7.4). USB1 is high speed at 0x4009_4000 with its PHY at
0x4003_8000, needs the 16 MHz crystal, a PLL start sequence with a
15 microsecond gap, and keeps its endpoint list and buffers inside the
16 KB USB RAM at 0x4010_0000, which is device-type memory where an
unaligned access faults (UM 43.3, 43.6.3, 44.3, Table 850). NXP's
examples on this board choose USB1. Which connector reaches which
controller is the open question and comes from the schematic. Full
speed on USB0 is the simpler driver if its connector exists, and CDC
needs three endpoints (AN12458).

## Phase 13: flash, boot and in-field programming (assessed 2026-09-08; half done)

The goal is a `flash` bench, a settings page that survives reflashing,
and a probe-free way to load images.

What was found, all on the board: the ROM's flash driver cannot be
called from this kernel. Its API tree (0x1300_10F0, version 3.0.0)
carries a pointer into SRAMX and the ISP chapter reserves the bottom
of SRAM0 and the middle of SRAMX for the ROM's stack and data
(8.3.4.2); those are the kernel's and the cross-core area's, and one
call to `flash_init` took core 0 down with interrupts off and core 1
held. The flash controller driven directly (`thyra_drivers::lpc55::
flashctl`) erases and programs correctly: a page programmed through
WRITE and PROGRAM read back its pattern over the bus. What is missing
is a read of a page whose state is unknown: an erased page faults the
core on a bus read (5.7.13), the controller's blank check answered
FAIL for every page including one it had just erased, its single-word
read command returned data unrelated to the address, and a DMA read
flagged an error on programmed pages too. A run-time store (the 32 KiB
at 0x48000 the tree reserves) waits on one of those being understood;
the ISP path is untouched.

Flash is 640 KB in 512-byte pages and 32 KB sectors, with the top 10 KB
reserved for the protected flash region (UM Table 4, 46.3.3.1; AN12949
2.1). An erased page reads as an uncorrectable ECC error and an AHB
read of it faults, while the controller's read command does not; a
blank check comes before any read of unknown pages (UM 5.7.13, 5.3;
AN12949 2.2, 3.4). Programming runs only at 100 MHz or below with
prefetch off, so the 150 MHz core must drop before writing (UM 5.3,
4.5.61). The manual and AN12949 both say to use the ROM flash API, whose
driver table is the fourth entry at 0x1301_10F0, with `flash_init`,
`flash_erase`, `flash_program` and the verify calls, 512-byte aligned,
and a `sysFreqInMHz` field the caller fills; the ROM borrows RAM at
0x3000_0000 to 0x3000_5000 and 0x1400_1000 to 0x1400_6000 while it runs
(UM 9.3.1, 9.3.2, 8.3.4.2). The last 32 KB sector is never erased
because the protected region lives in it (AN12949 3.2).

The ISP path is that holding SW1 (ISP0, P0.5) low at reset enters the ROM's
serial loader on the console UART, autobauding from the 0x5A 0xA6 ping
between 9600 and 1,000,000 baud, and also on USB HID (UM 6.3, 8.8.1,
Table 176). A host-side loader in `xtask` speaking that protocol would
flash the board with nothing but the VCP, which is worth having for
anyone without the probe working.

## Phase 14: security, last and deliberately

Nothing in this phase is planned for implementation; it records what
the documents say so that the earlier phases do not paint the port into
a corner.

The CMPA and CFPA pages configure secure boot, PRINCE encryption, the
ISP default and the debug ports; programming a page's SHA-256 digest
makes it permanent, and the wrong pair of DCFG_CC_SOCU bits disables the
debugger permanently, "no way back" in AN13037's words (UM 10.2.4, 10.3,
Table 1066; AN13037 3.2). The rule for this board is that no phase
writes the CMPA, the CFPA or the SOCU words. Debug authentication,
PRINCE (off unless CMPA enables regions, UM 47.17.1), the PUF key store
(UM 47.11; AN12324), CASPER (UM 49) and TrustZone (UM 46) are documented
here for a later project, not this one. If the image ever moves to a
TrustZone-disabled header (bit 14 of word 0x24), the ROM switches to the
non-secure state and locks the TrustZone registers before jumping (UM
7.5.3.1.1), which is the one header change that would fit the current
non-secure-alias drivers exactly.

## The `/dev` this ends with

console, clk, timer0, wdg0, rtc0, pwm0, accel0, i2c4, crc0, rng0,
hash0, adc0, temp0, dma0, spi8, sd0, mailbox0, usb0 or usb1, flash0.
Each arrives with the phase that proves it, and `cat` of each reads
the hardware, not a cached value.

## Quick reference

| Block | Base (non-secure) | AHB clock | Functional clock | IRQ | UM |
|---|---|---|---|---|---|
| SYSCON | 0x4000_0000 | always | | | 4 |
| IOCON | 0x4000_1000 | CTRL0 bit 13 | | | 15 |
| PINT | 0x4000_4000 | CTRL0 bit 18 | | 4 to 7, 32 to 35 | 19 |
| INPUTMUX | 0x5000_6000 | CTRL0 bit 11 | | | 18 |
| CTIMER0 to 4 | 0x4000_8000, 0x4000_9000, 0x4002_8000, 0x4002_9000, 0x4002_A000 | CTRL1 bits 26, 27, 22; CTRL2 bits 21, 22 | CTIMERCLKSELn | 10, 11, 36, 13, 37 | 24 |
| SCT | 0x4008_5000 | CTRL1 bit 2 | SCTCLKSEL | 12 | 23 |
| WWDT | 0x4000_C000 | CTRL0 bit 22 | FRO 1 MHz, WDTCLKDIV | 0 | 29 |
| RTC | 0x4002_C000 | CTRL0 bit 23 | 32 kHz, RTCOSC32K | 29 | 27 |
| OS timer | 0x4002_D000 | CTRL1 bit 1 | PMC OSTIMER | 38 | 30 |
| GPIO | 0x4008_C000 | CTRL0 bits 14, 15 | | | 16 |
| Flexcomm 0 to 7 | 0x4008_6000 to 0x4008_A000, 0x4009_6000 to 0x4009_8000 | CTRL1 bits 11 to 18 | FCCLKSELn, FLEXFRGnCTRL | 14 to 21 | 31 to 34, 36 |
| HS SPI (Flexcomm 8) | 0x4009_F000 | CTRL2 bit 28 | HSLSPICLKSEL | 59 | 34 |
| DMA0, DMA1 | 0x4008_2000, 0x400A_7000 | CTRL0 bit 20, CTRL2 bit 1 | | 1, 58 | 21 |
| SDIF | 0x4009_B000 | CTRL2 bit 3 | SDIOCLKSEL, SDIOCLKDIV | 42 | 22 |
| ADC | 0x400A_0000 | CTRL0 bit 27 | ADCCLKSEL, ADCCLKDIV | 22 | 38 |
| CRC | 0x4009_5000 | CTRL0 bit 21 | | | 45 |
| RNG | 0x4003_A000 | CTRL2 bit 13 | | | 47.15 |
| Hash-Crypt | 0x400A_4000 | CTRL2 bit 18 | | 54 | 47.13 |
| USB0 device | 0x4008_4000 | CTRL1 bit 25 | USB0CLKSEL, 48 MHz | 28 | 40 |
| USB1 device, PHY | 0x4009_4000, 0x4003_8000 | CTRL2 bits 5, 6, 7 | crystal, PHY PLL | 47, 46 | 43, 44 |
| Mailbox | 0x4008_B000 | CTRL0 MAILBOX | | 31 | 51 |
| Flash controller | 0x4003_4000 | always | | 0 | 5 |
| ROM API table | 0x1301_10F0 | | | | 9.3.1 |
