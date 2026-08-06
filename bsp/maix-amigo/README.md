# Sipeed MAiX Amigo (Kendryte K210)

First machine-mode target. The K210 implements **M and U modes only**:
no supervisor mode, no usable MMU, and no SBI. `arch/riscv64` is built
with its `m-mode` feature, which selects the machine CSRs in the boot,
trap and switch assembly.

## Facts

| what | value | source |
| --- | --- | --- |
| cores | 2 x RV64IMAFDC | Linux `k210.dtsi` |
| privilege modes | M and U only | Linux RISC-V NOMMU work |
| CPU clock | ~398.7 MHz | the SoC reports it at boot |
| CLINT | `0x0200_0000` | `k210.dtsi` |
| PLIC | `0x0C00_0000`, 65 sources | `k210.dtsi` |
| UARTHS (console) | `0x3800_0000`, IRQ 33 | `k210.dtsi` |
| UART1/2/3 | `0x5021/0x5022/0x5023_0000`, IRQ 11..13 | `k210.dtsi` |
| SRAM | 8 MiB from `0x8000_0000`, no DRAM | `k210.dtsi` |
| CLINT timebase | 7.8 MHz, independent of CPU clock | `k210.dtsi` |
| load address | `0x8000_0000` | boot ROM copies flash to SRAM |

The console UART is a SiFive UARTHS, **not** a 16550: readiness lives
in bit 31 of the data registers, inverted between transmit (full) and
receive (empty). See `drivers/src/uarths.rs`.

## Hardware setup

The board carries a "Sipeed USB to Dual Uart" bridge and enumerates two
ports. The **second** is the K210 console at 115200 8N1.

## Loading

`kflash --sram` loads to `0x8000_0000` and boots without touching SPI
flash, so the stock MaixPy firmware survives and iteration is fast.

```sh
python3 -m kflash -p /dev/cu.usbserial-<second> -b 115200 -s target/maix-amigo.bin
```

**The second serial port must be open** for ISP entry to work. With
`/dev/cu.usbserial-100` (the first of the two) held open by any
process, kflash reports "Automatically detected goE/kd233/bit_mic" and
downloads immediately. Without it, every board profile fails at
"Greeting fail" and auto-detection fails too, though the K210 does
still reset: MaixPy re-prints its banner. The DTR and RTS states on
the held port are almost irrelevant; three of four combinations work.

So a load is two commands:

```sh
python3 -c "import serial,time; serial.Serial('/dev/cu.usbserial-100',115200); time.sleep(40)" &
python3 -m kflash -p /dev/cu.usbserial-101 -b 115200 -s target/maix-amigo.bin
```

## Status

- [x] board.dts, UARTHS driver, image crate, linker script
- [x] `m-mode` feature in `arch/riscv64`: machine CSRs in boot, trap
      and switch assembly, selected by an `MMODE` assembler symbol
- [x] hart 1 parked at boot, since no SBI released a single hart
- [x] loading into SRAM via kflash, MaixPy left intact
- [x] **first boot: banner out of UARTHS on hardware**
- [ ] machine-mode timer via CLINT `mtimecmp` (no SBI to call)
- [ ] trap dispatch on `mcause`, PLIC through M-mode `mie.MEIE`
- [ ] scheduler, then the validation suite
- [ ] PMP-based stack guards, which would make this the first RISC-V
      target here with overflow protection
