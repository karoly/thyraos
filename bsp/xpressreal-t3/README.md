# XpressReal T3 (Realtek RTD1619B)

4× Cortex-A55 (ARMv8-A). First board where ThyraOS runs at **EL2** and
sets up its **own MMU**.

- **Console**: UART0 `0x9800_7800` → 40-pin header pin 8 (TX), pin 10
  (RX), pin 6 (GND), 3.3 V, **460800 8N1**. Not 115200 like the other
  boards. Synopsys DW 16550, `reg_shift = 2`.
- **Run**: `cargo xtask run t3 [--example NAME]` — `loady 0x10000000`,
  `dcache flush`, `icache off`, `go`. Nothing is written to storage; the
  eMMC FydeOS install is untouched.
- **U-Boot**: 2024.01, prompt `Realtek> `, `bootdelay=2`.
- **Reset**: the shell's `reboot` works (PSCI via SMC), so reloading does
  not need a power cycle.

## Facts

| what | value | source |
| --- | --- | --- |
| UART0 | `0x9800_7800`, `reg_shift = 2`, 27 MHz | vendor DT; confirmed by `md` (LCR=0x03, IIR=0xc1) |
| GIC | v3 — GICD `0xff10_0000`, GICR `0xff14_0000` | vendor DT; confirmed in use |
| timer | EL2 physical, **INTID 26** | see below; 100.7 Hz measured |
| CPU clock | 1500 MHz | U-Boot `bdinfo` |
| DDR | 2666 MT/s (DC0), 3201 MT/s (DC1); 2 GiB (3.9 GiB effective) | U-Boot banner |
| DRAM bank 0 | `0x0004_0000`–`0x7fff_ffff` | `bdinfo` |
| load address | `0x1000_0000` | clear of U-Boot's relocation `0x03f6_0000` and its stack/FDT/tables from `0x7f13_xxxx` |
| PSCI | 1.0, conduit `smc` | vendor DT |
| SCPU wrapper | `0x9801_d000` | `rtd16xxb.dtsi` `syscon@1d000` on rbus `0x9800_0000` |
| thermal | `0x9801_db00` | `thermal-sensor@b00` in the wrapper; reads 48.6 °C |
| ISO GPIO | `0x9800_7100` | `gpio@100` in `iso`; 82 pins, three banks of 32 |
| LED1 / LED2 | GPIO 62 / GPIO 47 | board DT `pwr-led` / `ssd-led` |
| User_KEY | GPIO 26 | board DT `gpio-keys` |
| DRAM | 6 banks, 3.95 GiB usable, LPDDR4 2666/3201 MT/s | `bdinfo`, U-Boot banner, schematic p.05 |

Authoritative source for this SoC is the board's own vendor kernel,
<https://github.com/XpressReal/linux>: `rtd16xxb.dtsi`,
`rtd1619b-bleedingedge.dtsi` (U-Boot identifies the board as "Realtek
Bleeding Edge EVB eMMC"), and the drivers there. There is no public TRM.
RTD1619 (non-B) trees from third-party BSPs differ in ways that matter —
see the thermal driver.

## The exception level selects the timer

U-Boot hands off at **EL2**: `boot_jump_linux()` ends in
`armv8_switch_to_el2`, and its `do_nonsec_virt_switch()` on ARM64 only
kicks secondaries and disables the D-cache, configuring no GIC state.

Linux's `is_kernel_in_hyp_mode()` is `CurrentEL == EL2`, so
`arch_timer_select_ppi()` returns `ARCH_TIMER_HYP_PPI`. The vendor DT
lists four timer interrupts and no hyp-virt entry, making that
`GIC_PPI 10` → **INTID 26**. That case programs `CNTP_*`, which under VHE
at EL2 is the EL2 physical timer.

PPI 27 (virtual) and PPI 30 (non-secure physical) are in GIC Group 0 here
and unreachable from the normal world: they go pending on the
redistributor while `ICC_HPPIR1_EL1` and `ICC_HPPIR0_EL1` both read 1023,
and `GICR_IGROUPR0` is Secure-only so the grouping cannot be changed.
Nothing on this board uses them, which is why firmware never configured
them.

`boot.s` therefore stays at EL2 and sets `HCR_EL2.E2H`, so every `*_EL1`
register the kernel writes redirects to its EL2 equivalent.
`timer_intid()` returns 26 at EL2 and 30 below it.

## Gotchas

- **`ICC_SRE_EL2.Enable`** must be set before EL1 may touch any `ICC_*`
  register. `boot.s` does it while still at EL2.
- **The PSCI conduit follows `CurrentEL`**: `SMC` at EL2, `HVC` below. An
  `HVC` from EL2 under VHE returns to our own vectors, so the call never
  reaches EL3 and the board halts instead of resetting.
- **Dropping to EL1 leaves EL1 with no translation regime.** ARMv8 then
  treats memory as Device-nGnRnE, where `LDXR`/`STXR` are unsupported, and
  the first `Task::spawn` aborts with `esr 0x96000035` (DFSC 0x35).
  `arch/aarch64::init_mmu` builds a flat map instead: 512 × 1 GiB blocks,
  DRAM Normal Inner-Shareable Write-Back, everything else Device.
- **`md` on the GIC region resets the board.** `0xff10_0000` is not mapped
  by U-Boot, so the read faults (`esr 0x96000005`) and U-Boot resets.
  Verify GIC state from our own code, under our own mapping.
- **The Y-modem terminator differs by U-Boot vintage.** 2024.01 ACKs the
  first EOT and sends `C` for the next file; a second EOT is answered with
  `CAN` and cancels the transfer. 2015.04 (Pico-Pi, Duo S) NAKs the first
  and needs a second. xtask sends one and repeats only if the receiver has
  not moved on.
- **Install exception vectors before the interrupt controller.**
  `init_cpu()` is separate from `init_irqs_and_timer*` so faults report
  themselves during bring-up.
- **Board-level polarity is not in the device tree.** LED2 and User_KEY
  are both active-low on hardware, while the DT marks them
  `GPIO_ACTIVE_HIGH` — that flag describes the SoC-side net, and LED2
  reaches its LED through an inverting transistor (Q4) while User_KEY is
  biased high and switches to ground. Verify polarity on the board.
- The USB-serial adapter's device node changes across a board power cycle;
  address it by `/dev/serial/by-id/...`.

## Status

- [x] EL2/VHE boot, own MMU, GICv3, preemptive shell at 100 Hz
- [x] die temperature (`temp`)
- [x] GPIO — `led` and `button` over the shared board contract
- [x] `lsmem` — six DRAM banks
- [ ] `lscore` measured column: the PMU cycle counter reads 0 here
- [ ] SMP across the 4 cores via PSCI (`smc`)
