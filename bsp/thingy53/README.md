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

**nPM1100 PMIC**: no digital interface, nothing to drive. Battery
voltage is read by the SoC ADC instead: `BAT_MEAS` on P0.06 through a
divider (2.8-4.2 V becomes 360-540 mV), with the divider enabled by
`BAT_MEAS_ENABLE` on P0.16.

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

Next:

3. **Link layer**: answer `CONNECT_IND`, follow the channel hop
   sequence, honour the connection interval and supervision timeout,
   and turn the radio around within the 150 us inter-frame space. This
   is the hard part; the radio driver's `listen()` is the starting
   point for receive.
4. **ATT/GATT server**: L2CAP over the link layer, an ATT server
   (find/read-by-type/read-by-group/read) and a small GATT database
   holding GAP, GATT and the Battery Service.
5. **Real battery**: sample `BAT_MEAS` and publish it instead of the
   placeholder the advertiser sends today.
