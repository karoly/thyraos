# Sipeed MAiX Amigo (Kendryte K210)

First machine-mode target, and the first where ThyraOS owns the whole
machine: the K210 implements **M and U modes only**, so there is no
supervisor mode, no usable MMU, and no SBI. `arch/riscv64` is built
with its `m-mode` feature, which selects the machine CSRs in the boot,
trap and switch assembly and swaps SBI for the CLINT in the Rust
paths: `mtimecmp` is the timer, the per-hart `msip` word is the
software interrupt (`mip.MSIP` is read-only), and the PLIC is driven
as context 0 through `mie.MEIE`.

The validation suite passes **71/71 on the hardware**.

## Facts

| what | value | source |
| --- | --- | --- |
| cores | 2 x RV64IMAFDC | Linux `k210.dtsi` |
| privilege modes | M and U only | Linux RISC-V NOMMU work |
| CPU clock | ~398.7 MHz | the SoC reports it at boot |
| CLINT | `0x0200_0000` | `k210.dtsi`; timer + msip proven on hardware |
| PLIC | `0x0C00_0000`, 65 sources, context 0 = hart 0 M-mode | `k210.dtsi`; proven |
| UARTHS (console) | `0x3800_0000`, IRQ 33 | `k210.dtsi`; rx interrupt proven |
| UART1/2/3 | `0x5021/0x5022/0x5023_0000`, IRQ 11..13 | `k210.dtsi` |
| sysctl | `0x5044_0000`; soft reset at `+0x30` bit 0 | Linux `k210-sysctl.h`; reset proven |
| SRAM | 6 MiB general from `0x8000_0000`, no DRAM | `k210.dtsi` |
| AI SRAM | 2 MiB at `0x8060_0000`, needs the KPU clock | `k210.dtsi`; kept out of the pool |
| CLINT timebase | 7.8 MHz, independent of CPU clock | `k210.dtsi` |
| load address | `0x8000_0000` | boot ROM copies flash to SRAM |

The console UART is a SiFive UARTHS, **not** a 16550: readiness lives
in bit 31 of the data registers, inverted between transmit (full) and
receive (empty), and the interrupt-enable/pending registers follow
FIFO watermarks with no latch. See `drivers/src/uarths.rs`. The
suite's interrupt-latency probe has a UARTHS-specific trigger for the
same reason: poking 16550 registers into this block wedges the board
(spinning on an `LSR` that does not exist).

Two M-mode traps that cost real debugging time:

- **`rdtime` traps.** There is no firmware beneath us to emulate the
  `time` CSR, so the timebase is read from the CLINT's `mtime` and
  cycle counts come from `rdcycle`, which works at every privilege
  level.
- **The FPU is off at reset** (`mstatus.FS` = Off) and the context
  switch saves f-registers, so without `boot.s` enabling FS the first
  switch dies on an illegal instruction. Under SBI the firmware had
  always done this for us.

## Hardware setup

The board carries a "Sipeed USB to Dual Uart" bridge and enumerates two
ports. The **second** is the K210 console at 115200 8N1.

## Loading

```sh
cargo xtask run maix     # build, kflash --sram, tail the console
cargo xtask test maix    # same, with the suite image; parses the verdict
```

`kflash --sram` loads to `0x8000_0000` and boots without touching SPI
flash, so the stock MaixPy firmware survives (`reboot` lands back in
it) and iteration is fast.

What xtask automates, learned the hard way:

- **The first port must be held open for ISP entry**, and held through
  pyserial: it applies termios and raises DTR/RTS on open, and a bare
  `open()` of the same device does not gate the boot pin. Without the
  hold, every kflash board profile fails at "Greeting fail".
- **The holder must be killed before the loaded image runs**, or the
  console stays silent.
- **ISP entry is flaky even when held right**: it takes roughly every
  other attempt, so the loader retries up to four times. Before each
  try it deasserts the console's DTR/RTS via a quick pyserial
  open/close: a residual asserted state once produced eight straight
  "Greeting fail"s, cleared by exactly this.
- **Do not attach to the console with pyserial** (or anything that
  raises DTR/RTS): those lines are the K210's reset/boot straps on
  this bridge. Plain open + `stty` while holding the fd (macOS reverts
  termios on last close) is safe; it is what `tail_console` does.

Manual fallback:

```sh
python3 -c "import serial,time; serial.Serial('/dev/cu.usbserial-<first>',115200); time.sleep(40)" &
python3 -m kflash -p /dev/cu.usbserial-<second> -b 115200 -s target/maix-amigo.bin
```

## Status

- [x] board.dts, UARTHS driver, image crate, linker script
- [x] `m-mode` feature in `arch/riscv64`: machine CSRs in boot, trap
      and switch assembly, CLINT timer/msip and `mcause` dispatch in
      the Rust paths
- [x] hart 1 parked at boot, since no SBI released a single hart
- [x] loading through `cargo xtask run|test maix`, MaixPy left intact
- [x] full kernel on hardware: preemptive scheduler, UARTHS console
      interrupt through the PLIC, shell
- [x] **validation suite 71/71 on hardware** (ctx switch 3045 cyc ≈
      7.8 us at ~400 MHz)
- [x] `reboot` through the sysctl soft reset, back into the flash
      firmware
- [ ] SMP: hart 1 bring-up via CLINT IPI (no PSCI, no SBI HSM)
- [ ] AI SRAM: enable the KPU clock, then grow the pool by 2 MiB
- [ ] PMP-based stack guards, which would make this the first RISC-V
      target here with overflow protection
