# Nordic Thingy:53 (nRF5340)

Two Cortex-M33 cores, both running their own ThyraOS kernel:

- **Application core** (`app/`, cluster 0): flash 0x0000_0000, RAM
  0x2000_0000. Owns the console, the RGB LED and the board GPIOs.
- **Network core** (`net/`, cluster 1): flash 0x0100_0000, RAM
  0x2100_0000. Owns the 2.4 GHz radio. Held in reset until the
  application core releases it.

Build and flash both images at once:

```
cargo xtask run thingy --example shell
```

## Console is RTT, not a UART

The debug header carries SWD only, so the kernel log lives in a RAM
ring the probe reads (`drivers/src/rtt.rs`). To use it, hold a J-Link
session open and talk to its telnet server:

```
JLinkExe -NoGui 1 -device NRF5340_XXAA_APP -if SWD -speed 4000 \
         -RTTTelnetPort 19021 -CommandFile <file with: connect / Sleep N / qc>
# then connect to localhost:19021
```

The network core has no console of its own: it writes into a
`ByteRing` in the top 8 KiB of application RAM (`SHARED_RING` in the
board tree), reachable because the application core marks the network
core's bus transactions Secure (SPU `EXTDOMAIN[0].PERM`), and the
application core's log pump forwards it to RTT.

**Attaching J-Link resets the SoC.** Every connect stops the running
firmware, so do not attach while judging whether something works
visually; hand the board back with a `r`, `g`, `qc` script and leave
it alone.

## Silicon lessons (all learned the hard way)

**The RF front end must be pulsed, not held on.** An nRF21540 PA/LNA
sits between the SoC and the antenna. Holding its `TX_EN` high
continuously browns the board out: it runs a few seconds, then *both*
cores die at once, with no fault message, and a power cycle merely
repeats it. Symptoms that look like software (the LED freezing, BLE
vanishing, apparent lockups) were all this one fault. `TX_EN` is
therefore handed to the network core with `PIN_CNF.MCUSEL` and keyed
only around each packet. **When both cores stop together and nothing
is printed, suspect power before software.**

**P1.10 is antenna select, not power-down.** High selects the on-board
antenna; low routes transmit into the terminated port, so the radio
transmits and the receiver still hears strong nearby traffic by
coupling, while nothing radiates out. That asymmetry is confusing:
a working receiver does not prove the antenna path. The board's own
pin map is the authority (P0.30 `TX_EN`, P1.11 `RX_EN`, P1.12 `MODE`,
P0.24 `CSN`). The FEM has no power-down GPIO here.

**The Cortex-M33 MPU has only 8 regions**, too few for one guard per
task slot, so stacks are guarded with `MSPLIM` armed on every context
switch instead (`arch/armv7em`, feature `v8m`). Without it a stack
overflow in a high slot corrupted MSP and locked the core up hard
rather than killing one thread.

**Recovering a protected part.** A factory-fresh nRF5340 refuses flash
loaders (J-Link's RAMCode times out, `probe-rs erase` times out). Fix
with a CTRL-AP `ERASEALL` over raw SWD: select AP2 (`SWDWriteDP 2,
0x02000000`; its IDR reads 0x12880000), write 1 to AP register 1, poll
AP register 2 until it clears (~4 s).

**macOS is a poor BLE scanner.** CoreBluetooth (and `bleak`) failed to
surface advertisements a phone showed clearly. Verify BLE on a phone
scanner app, not the Mac.

**Idle must not WFI: SysTick freezes in sleep and the core never
wakes.** WFI stops the CPU clock on this SoC, and SysTick (the
kernel's only tick) stops with it, so the first idle period with
nothing already pending is a sleep that never ends. Both cores froze
100 to 200 ms into every standalone boot; with a debugger attached the
same firmware ran for hours, because debug access keeps the CPU clock
running through WFI. Constant-latency mode does NOT help (it keeps
regulators and HFINT ready, not the CPU clock). Idle is a plain spin
until the tick moves to a source that survives sleep (RTC or TIMER).
Corollary: "verified working" means verified with the debugger
DETACHED; every attached observation of sleep behaviour is a lie.
The post-mortem instruments that cracked this are worth keeping: RAM
liveness counters readable over SWD after death, and RESETREAS
printed and cleared at each boot (an empty RESETREAS after a freeze
is what separates a wedged sleep from any reset-causing theory).

**nPM1100 PMIC**: no digital interface, nothing to drive. Battery
voltage is read by the SoC ADC instead: `BAT_MEAS` on P0.06 (SAADC
AIN2) through a 1.5 M over 180 k divider, so the pin sees
V_bat * 180/1680 (2.8 to 4.2 V becomes 300 to 450 mV), with the
divider enabled by `BAT_MEAS_ENABLE` on P0.16. An earlier note here
claimed 360 to 540 mV; that ratio matches no resistor pair on the
schematic and was wrong.

## Bluetooth: where the stack stands

Goal: a paired Apple host reads the Thingy's battery through the
standard GATT Battery Service (0x180F). Apple's proximity-pairing
protocol, which is what produces the product picture and pairing card,
needs a model ID Apple recognises and is deliberately not attempted.

Done:

1. Network core boots and runs a kernel (`net/src/main.rs`).
2. `RADIO` driver (`drivers/src/nrf53/radio.rs`) puts a real
   connectable `ADV_IND` on the three primary channels, carrying the
   device name, the Battery Service UUID and a battery byte. Verified
   in a phone scanner.
3. **Link layer** (`drivers/src/nrf53/ble_ll.rs` for timing,
   `net/src/ble.rs` for meaning): answers `CONNECT_IND`, follows the
   channel hop sequence (selection algorithm #1; the advertisement
   never sets the ChSel bit, so an initiator may not use #2), honours
   the connection interval, window widening and supervision timeout,
   and applies connection-update and channel-map instants. The 150 us
   inter-frame space is not a software deadline: the radio's
   DISABLED->TXEN/RXEN shortcuts plus the TIFS register turn the
   packet around in hardware, and software has ~140 us to patch
   PACKETPTR and the FEM lines before the response leaves. Timing
   comes from net-core TIMER0 as a free 1 MHz counter; connection
   events run with interrupts off (bounded to six exchanges), the
   task sleeps normally between them.
4. **ATT/GATT server** (`net/src/ble.rs`): L2CAP (ATT channel only,
   ATT_MTU 23 so every frame fits one 27-byte LL packet), the request
   set a discovery needs (MTU, find-information, find-by-type-value,
   read-by-type, read-by-group-type, read, blob, CCCD write), and a
   ten-handle database: GAP, empty GATT, and Battery (0x180F) with a
   read/notify Battery Level (0x2A19). Optional link procedures
   (encryption, length and PHY updates, ping) are declined with
   LL_UNKNOWN_RSP, which legally pins the link at 1 Mbit / 27 bytes.
5. **Real battery**: the app core samples `BAT_MEAS` (SAADC AIN2,
   `drivers/src/nrf53/saadc.rs`) every 10 s with the divider gated by
   P0.16, maps voltage to percent on a LiPo curve, and publishes one
   tagged word into the shared region (`BATT_MAILBOX_OFF`); the net
   core folds it into the advertisement, the GATT value and, when a
   CCCD subscription asks, a notification.

The FEM's RX_EN moved to the network core alongside TX_EN (both via
`PIN_CNF.MCUSEL`): the LNA is keyed around each receive window the
same way the PA is pulsed around each transmit.

6. **Verified on the air** (2026-08-07, nRF Connect on a phone, board
   standalone): connects, discovers Generic Access, Generic Attribute
   and Battery Service with Battery Level and its CCCD, and reads a
   real battery percentage (100 on USB charge). The first live
   initiator the link layer ever faced.

Next:

7. An Apple host reading the Battery Service; a notification soak
   (subscribe, let the percentage move on battery power).
8. Restore a sleeping idle: move the kernel tick to a source that
   survives WFI (RTC or TIMER), then drop the spin.
9. Multiple simultaneous connections, encryption/pairing, and a
   second GATT service for the sensors are all unstarted.
