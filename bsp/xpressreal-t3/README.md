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

## The exception level decides which timer you get

The arch-timer PPIs 27 (virtual) and 30 (non-secure physical) are in GIC
Group 0 on this board and unreachable from the normal world: they go
pending on the redistributor and `ICC_HPPIR1_EL1`/`ICC_HPPIR0_EL1` both
read 1023, and `GICR_IGROUPR0` is Secure-only so the grouping cannot be
changed. It is tempting to conclude the firmware withholds the timer.

**It does not.** Linux runs on this board with the same `arm,armv8-timer`;
what differs is the exception level, and the sources say so exactly:

- U-Boot's `boot_jump_linux()` ends in
  `armv8_switch_to_el2(..., ES_TO_AARCH64)` — the OS is entered at **EL2**.
  Its `do_nonsec_virt_switch()` on ARM64 is only `smp_kick_all_cpus()` and
  `dcache_disable()`, so it configures no GIC state; the exception level is
  the *only* relevant difference between `booti` and `go`.
- Linux's `is_kernel_in_hyp_mode()` is literally `CurrentEL == EL2`, so
  `arch_timer_select_ppi()` returns `ARCH_TIMER_HYP_PPI`. The vendor DT
  lists four timer interrupts with no hyp-virt entry, making that
  `GIC_PPI 10` → **INTID 26**.
- That case shares `set_next_event_phys` with the physical timers, i.e. it
  programs `CNTP_*` — which under VHE at EL2 *is* the EL2 physical timer.

So PPIs 27 and 30 are simply not used by anything on this board, which is
why nobody configured them for the normal world. Dropping to EL1 threw
away the exception level that owns the working timer.

`boot.s` therefore **stays at EL2** when the previous stage hands off
there, setting `HCR_EL2.E2H` (VHE) so every `*_EL1` register this kernel
writes — `SCTLR`, `VBAR`, `TTBR0`, `TCR`, `MAIR`, `CPACR`, `CNTP_*` —
redirects to its EL2 equivalent. The kernel stays written for EL1 and
needs no changes; `timer_intid()` mirrors Linux's selection (EL2 → 26,
otherwise 30). QEMU still enters at EL1 and is unaffected.

Measured on the board afterwards: `ISENABLER0 0x4000000` (bit 26) and
5639 ticks in 56 s — 100.7 Hz against a nominal 100.

## Status

- [x] console, U-Boot chainload, EL2→EL1, own MMU, `kernel::main` to
      completion — "core 0 (cluster 0) online" on the A55
- [x] `drivers/gicv3.rs` — redistributor woken via `GICR_WAKER`, CPU
      interface driven through `ICC_*_EL1`. Correct, and exercised here.
- [x] **preemptive scheduling** — EL2/VHE + the hyp timer PPI (INTID 26);
      interactive shell with `lscore`, `ps`, `free`, `uptime`
- [ ] SMP across the 4 A55s via PSCI (`smc`)
- [ ] `lsmem` data — DRAM banks are known from `bdinfo` but not yet
      declared
- [ ] `lscore` measures nothing: the PMU cycle counter reads 0 here, so
      the clock is declared (1500 MHz, from `bdinfo`) rather than measured
