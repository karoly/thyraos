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

**BLOCKED: ISP entry.** kflash's DTR/RTS toggling resets the K210
(MaixPy re-prints its banner) but does not put it into ISP mode. None
of kflash's board profiles work: `dan`, `bit`, `bit_mic`, `kd233`,
`goE`, `goD`, `maixduino`, `trainer` all fail at "Greeting fail", as
does auto-detection, on both serial ports.

The Amigo is not among kflash's known boards, so its ISP pin is wired
differently. What has not been tried: holding a BOOT button across a
reset, and driving the modem-control lines of the first port while
flashing over the second.

## Status

- [x] board.dts, UARTHS driver, image crate, linker script
- [x] `m-mode` feature in `arch/riscv64`: machine CSRs in boot, trap
      and switch assembly, selected by an `MMODE` assembler symbol
- [x] hart 1 parked at boot, since no SBI released a single hart
- [ ] **loading the image: blocked on ISP entry**
- [ ] machine-mode timer via CLINT `mtimecmp` (no SBI to call)
- [ ] trap dispatch on `mcause`, PLIC through M-mode `mie.MEIE`
- [ ] scheduler, then the validation suite
- [ ] PMP-based stack guards, which would make this the first RISC-V
      target here with overflow protection
