# Connecting to a board

What each supported board needs in the way of cables, adapters and host
software, and how the harness reaches it. Board-specific silicon notes
live in each `bsp/<name>/README.md`; this page is about getting a
console and loading an image.

## Host software

| tool | needed for | notes |
| --- | --- | --- |
| rustup | everything | cross targets install on first build |
| `qemu-system-aarch64`, `qemu-system-riscv64` | the two emulated targets | no hardware |
| SEGGER J-Link tools (`JLinkExe`) **or** `probe-rs` | XMC4700, LPC55S69, FRDM-MCXN947 | the harness tries `JLinkExe` first, then `probe-rs`; the LPC's and the FRDM's on-board probes speak CMSIS-DAP, so there only probe-rs works |
| a terminal program (`picocom`, `screen`, `minicom`) | attaching by hand | the harness does not need one |

Nothing else. Flashing the DISCO is a file copy, and the U-Boot boards
are loaded over their own serial line.

## Serial adapters

Three boards have a USB-serial bridge on board and need only a USB
cable. Two expose raw UART pins on a header and need a **3.3 V USB-TTL
adapter**; 5 V adapters will damage them.

If you have no USB-TTL adapter, `tools/disco-uart-bridge/` turns an
STM32H745I-DISCO into one. Set its `BAUD` to match the target before
flashing it.

On macOS a bridge appears as `/dev/cu.usbserial-*` (FTDI, CP210x,
CH340) or `/dev/cu.usbmodem*` (CDC-ACM, as used by ST-LINK and J-Link).
Use the `cu.*` node, not `tty.*`. On Linux they are `/dev/ttyUSB*` and
`/dev/ttyACM*`.

## Per board

### STM32H745I-DISCO

| | |
| --- | --- |
| cable | one USB micro-B to the ST-LINK port |
| adapter | none |
| console | ST-LINK virtual COM port, **460800** 8N1 |
| flashing | drag and drop: the board mounts as `DIS_H745XI` |
| reset | the black B2 button, or reflash |

`cargo xtask run disco` builds both the M7 and M4 images, combines
them, copies the result to the mass-storage volume, and confirms the
programmer consumed the file before tailing the console. Programming
resets the target, so reflashing the same image is also a remote
reset.

The ST-LINK VCP drops bytes under load. That is why suite output is
machine-readable with stable ids and a compact hex fail mask: results
merge across repeated runs.

### XMC4700 Relax Kit

| | |
| --- | --- |
| cable | one USB micro-B to the **debug** port (the one nearest the J-Link chip) |
| adapter | none |
| console | J-Link CDC virtual COM port, **115200** 8N1 |
| flashing | J-Link, via `JLinkExe`, or probe-rs |
| reset | flashing resets the target |

`cargo xtask run xmc` flashes and tails. If neither flasher is
installed the harness says so rather than appearing to hang.

### LPCXpresso55S69

| | |
| --- | --- |
| cable | one USB micro-B to the **Debug Link** port (P6, the LPC-Link2) |
| adapter | none |
| console | LPC-Link2 CDC virtual COM port, **115200** 8N1; appears as `/dev/cu.usbmodem<probe serial>` |
| flashing | probe-rs only: the LPC-Link2 on revision A2 runs CMSIS-DAP firmware, which J-Link tools do not speak |
| reset | flashing resets the target; `reboot` works too |

`cargo xtask run lpc` flashes and tails. The J-Link step prints
"unavailable" and falls through to probe-rs; probe-rs's own `reset`
afterwards logs `Dap(FaultResponse)`, which is noise on this chip:
the download's reset has already restarted the board. Only the
LPC-Link2 need be attached; a second CMSIS-DAP or J-Link probe on the
same host makes probe-rs's choice ambiguous.

### FRDM-MCXN947

| | |
| --- | --- |
| cable | one USB-C to the **MCU-Link** port (J17, the one nearest the reset button) |
| adapter | none |
| console | MCU-Link CDC virtual COM port, **115200** 8N1; appears as `/dev/cu.usbmodem<probe serial>` |
| flashing | probe-rs only (`--chip MCXN947`): the MCU-Link runs CMSIS-DAP firmware, which J-Link tools do not speak |
| reset | flashing resets the target; `reboot` works too |

`cargo xtask run mcxn` flashes both images and tails: core 1's ELF
first (its addresses put it in the second flash block), then core 0's
with `--reset`. As on the LPC, the J-Link
step prints "unavailable" and falls through to probe-rs, which is run
at 500 kHz SWD with `--reset` (its download leaves the core wherever
the flash loader stopped otherwise) and no separate reset: a probe-rs
`reset` that errors on this board wedges the MCU-Link until a USB
replug. By hand, `probe-rs download --reset --chip MCXN947 --speed 500
<elf>` and `probe-rs reset --chip MCXN947 --speed 200`. The LPCXpresso
may stay plugged in: the harness names each board's probe to probe-rs
by its USB id and picks the console port carrying that probe's serial
(`PROBE_RS_PROBE=1fc9:0143` by hand).

If an image hangs the bus at boot (the console silent from the first
line and probe-rs reporting USB timeouts even after a replug), boot
the ROM's ISP mode instead: unplug the USB cable, hold the ISP button
(SW3), plug in, wait two seconds, release. The bus is then idle and
probe-rs flashes as usual. A board stuck in a reboot loop still takes
a download, but the peer image's download may fail first; flash core
0 by hand then, and let the harness do both afterwards.

### PICO-PI-IMX7

| | |
| --- | --- |
| cable | one USB cable; the board carries an FTDI FT232R |
| adapter | none |
| console | **115200** 8N1 |
| loading | U-Boot, Y-modem into DRAM at `0x80800000` |
| reset | **no remote reset**: DTR and RTS are not wired to it |

The image is streamed into DRAM and never written to storage, so a bad
build is undone by a power cycle.

Getting back to U-Boot once ThyraOS is running requires unplugging and
replugging the USB cable. After the replug, let the board reach its
Linux `login:` prompt: the harness logs in and reboots into U-Boot by
itself. **Do not replug while the harness is running**, which pulls the
serial device out from under it.

### XpressReal T3

| | |
| --- | --- |
| cable | 3.3 V USB-TTL adapter to the 40-pin header |
| wiring | adapter GND to GND, adapter RX to pin 8 (UART0 TX), adapter TX to pin 10 (UART0 RX) |
| console | **460800** 8N1 |
| loading | U-Boot, Y-modem into DRAM |
| reset | ThyraOS `reboot` works (PSCI), and lands back in U-Boot |

If the board has booted its stock Linux, the harness cannot get back
to U-Boot in time. Start `cargo xtask test t3` and power-cycle the
board while it runs: the harness spams carriage returns for 60 seconds
to catch the autoboot countdown.

### Milk-V Duo S

| | |
| --- | --- |
| boot switch | set to **RV**, so the C906 is the main processor |
| storage | microSD with Milk-V's official image, which supplies OpenSBI and U-Boot |
| cable | 3.3 V USB-TTL adapter to the 40-pin header |
| wiring | adapter GND to pin 6, adapter RX to pin 8 (UART0 TX), adapter TX to pin 10 (UART0 RX) |
| console | **115200** 8N1 |
| loading | U-Boot, Y-modem into DRAM at `0x80200000` |
| reset | **no remote reset**: this SoC has no SBI SRST, so ThyraOS `reboot` parks the core |

Every reload costs a power cycle. The harness detects this and refuses
to send `reboot`, which would park the core and require the power
cycle anyway. After power-cycling, wait for the board to reach its
Linux `[root@milkv-duo]~#` prompt before starting the harness; from
there it reboots into U-Boot by itself.

Its USB-C port presents a network gadget, not a console. If no
`usbserial` device appears, the UART adapter is not connected.

### QEMU aarch64 and riscv64

No hardware. `cargo xtask run aarch64 --example shell` boots one;
ctrl-a x quits.

## Attaching a terminal by hand

The harness handles consoles itself; this is for poking at a running
board.

```sh
picocom -b 460800 /dev/cu.usbmodem2103        # DISCO
picocom -b 115200 /dev/cu.usbserial-XXXXXXXX  # i.MX7, Duo S
picocom -b 460800 /dev/cu.usbserial-XXXXXXXX  # T3
```

Two traps, both of which cost real time here:

**On macOS, termios reverts when the last file descriptor closes.**
Running `stty` in one process and reading in another gives you the
default rate, not the one you set. Configure the port while holding it
open. A wrong rate looks like a dead board.

**Two readers on one tty each get half the bytes.** Check `lsof` before
concluding the target is at fault, and do not attach a terminal while
the harness is running.

## When a board will not answer

1. Check a serial device exists at all (`ls /dev/cu.*`). No device
   means a cable, a port, or a charge-only USB lead.
2. Check the rate against the table above.
3. Check nothing else holds the port (`lsof`).
4. For U-Boot boards, check where the board actually is: it may be
   sitting in its own Linux, in U-Boot, or running ThyraOS, and the
   harness handles each differently.
