# XpressReal T3 (Realtek RTD1619B)

4× Cortex-A55 (ARMv8-A). Fourth architecture on silicon, and the first
board where ThyraOS sets up its **own MMU** rather than inheriting the
bootloader's.

- **Console**: UART0 at `0x9800_7800` → 40-pin header pin 8 (TX) /
  pin 10 (RX) / pin 6 (GND), 3.3 V, **460800 8N1** — note the rate is not
  115200 like every other board here. Synopsys DW 16550, `reg_shift = 2`.
- **Boot**: chainloaded from the stock U-Boot 2024.01. `loady 0x10000000`,
  then `dcache flush; icache off; go`. eMMC and its FydeOS install are
  untouched — the image goes straight into DRAM.
- **U-Boot prompt** is `Realtek> `, `bootdelay=2`,
  `bootcmd=run boot_chromium_os || run boot_yocto`.

## Facts

| what | value | source |
| --- | --- | --- |
| UART0 | `0x9800_7800`, `reg-shift = 2`, 27 MHz | vendor DT, **confirmed** by `md` (LCR=0x03, IIR=0xc1) and by our own banner |
| GIC | **v3** — GICD `0xff10_0000`, GICR `0xff14_0000` | vendor DT — **not** verifiable from U-Boot (see gotchas) |
| CPU clock | **1500 MHz** | U-Boot `bdinfo` |
| DDR | 2666 MT/s (DC0), 3201 MT/s (DC1); 2 GiB (effective 3.9 GiB) | U-Boot banner / `bdinfo` |
| DRAM bank 0 | `0x0004_0000`–`0x7fff_ffff` | `bdinfo` |
| load address | `0x1000_0000` | clear of U-Boot's relocation (`0x03f6_0000`) and its stack/FDT/tables (`0x7f13_xxxx`+) |
| PSCI | 1.0, conduit **smc** | vendor DT |

The RTD1619B has no public TRM, and mainline carries no `rtd1619b.dtsi` —
addresses were derived from `rtd16xx.dtsi` (the non-B RTD1619) and then
checked against the board.

## Gotchas found on silicon

- **U-Boot hands off at EL2.** `arch/aarch64` was written for EL1
  (`CPACR_EL1`, `VBAR_EL1`, the EL1 physical timer), so `boot.s` now reads
  `CurrentEL` and drops to EL1 — setting `HCR_EL2.RW`, opening the timer
  to EL1 via `CNTHCTL_EL2`, and zeroing `CNTVOFF_EL2`. It is a no-op where
  the previous stage already left us at EL1 (QEMU).
- **Dropping to EL1 leaves EL1 with no translation regime**, and ARMv8
  treats untranslated memory as Device-nGnRnE, where `LDXR`/`STXR` are
  unsupported. Every Rust atomic RMW in the kernel compiles to those, so
  the first `Task::spawn` aborted with
  `esr 0x96000035` — `DFSC 0x35`, "unsupported exclusive access". This is
  the same root cause as the Pico-Pi's `dcache off`, reached by a
  different route. `arch/aarch64::init_mmu` now builds a flat map: one
  4 KiB level-1 table of 512×1 GiB blocks, DRAM Normal Inner-Shareable
  Write-Back, everything else Device.
- **`md` on the GIC region resets the board.** `0xff10_0000` is not mapped
  by U-Boot, so the read takes a level-1 translation fault
  (`esr 0x96000005`) and U-Boot resets the CPU. GICv3 addresses therefore
  cannot be confirmed from the prompt — verify them from our own code,
  under our own mapping.
- **Y-modem's terminator differs by U-Boot vintage.** 2024.01 ACKs the
  first EOT and immediately sends `C` for the next file; a second EOT is
  answered with `CAN` and cancels the transfer. 2015.04 (Pico-Pi, Duo S)
  NAKs the first and requires the second. xtask now sends one EOT and only
  repeats it if the receiver has not already moved on.
- Install exception vectors **before** the interrupt controller. They used
  to be set inside `init_irqs_and_timer`; on a board being brought up
  before its GIC driver exists that leaves faults nowhere to go, turning
  the first bug into a silent hang. `init_cpu()` is now separate.

## The timer interrupt is blocked by secure firmware

Measured on the board, with the GICv3 driver working correctly:

```
GICR_TYPER 0x20 (affinity 0x0)   this really is core 0's redistributor
ISENABLER0 0x48000000            PPI 30 and PPI 27 both enabled
CNTV_CTL   0x5 (ISTATUS 1)       the timer fires
ISPENDR0   0x08000000            and goes pending at the redistributor
HPPIR1     1023                  Group 1 interface offers nothing
HPPIR0     1023                  Group 0 interface offers nothing either
IGROUPR0   0x0                   and the grouping cannot be changed
```

The interrupt reaches the GIC and stops there. `GICD_CTLR.DS == 0`, so the
GIC has two security states: `GICR_IGROUPR0` is a Secure register and
Non-secure writes are ignored — confirmed twice, once with a
read-modify-write and once with the blind `~0` write that Linux's
`gic_cpu_init` uses. The arch-timer PPIs stay in Group 0, which is routed
to **EL3**, so a Non-secure EL1 payload cannot receive them however it
asks. Enabling `ICC_IGRPEN0_EL1` and taking Group 0 as FIQ was tried and
`HPPIR0` reads 1023 too.

Things this rules *out*, all verified rather than assumed: wrong
redistributor frame (`TYPER` affinity is 0), the PPI not being enabled,
the timer not firing, the priority mask, and the choice of timer — the
vendor DT gives the standard `arm,armv8-timer` map (DT PPI numbers are
+16: 29 secure-phys, 30 non-secure-phys, 27 virtual, 26 EL2-phys), and
Linux's `arch_timer_select_ppi()` shows an arm64 kernel booted at EL2 uses
PPI 30 — the one we chose. Both 30 and 27 behave identically here.

The remaining avenue is the boot path, not the kernel: `go` jumps straight
to our image, whereas the vendor's `booti`/`bootm` path may hand off with
the GIC finalised for a Non-secure OS. That is the difference between us
and the FydeOS kernel that does get ticks on this board, and it is where
to look next.

## Status

**Not a working RTOS port on this firmware.** ThyraOS is preemptive by
definition; without a timer interrupt the scheduler cannot preempt, and a
cooperative fallback would only make the board *look* like it works while
withholding the one guarantee the kernel exists to provide. The board
therefore declares `preemptive: false` in its `BootInfo`, and the banner
says so out loud rather than printing "100 Hz preemptive".

- [x] console, U-Boot chainload, EL2→EL1, own MMU, `kernel::main` to
      completion — "core 0 (cluster 0) online" on the A55
- [x] `drivers/gicv3.rs` — redistributor woken via `GICR_WAKER`, CPU
      interface driven through `ICC_*_EL1`. Correct, and exercised here.
- [ ] **a timer interrupt at all** — blocked by firmware, see below
- [ ] SMP across the 4 A55s via PSCI (`smc`)
- [ ] `lsmem` data — DRAM banks are known from `bdinfo` but not yet
      declared
