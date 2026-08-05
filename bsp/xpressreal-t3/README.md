# XpressReal T3 (Realtek RTD1619B)

4× Cortex-A55 (ARMv8-A). First board where ThyraOS runs at **EL2** and
sets up its **own MMU**.

- **Console**: UART0 `0x9800_7800` → 40-pin header pin 8 (TX), pin 10
  (RX), pin 6 (GND), 3.3 V, **460800 8N1**. Not 115200 like the other
  boards. Synopsys DW 16550, `reg_shift = 2`.
- **Run**: `cargo xtask run t3 [--example NAME]`: `loady 0x10000000`,
  `dcache flush`, `icache off`, `go`. Nothing is written to storage; the
  eMMC FydeOS install is untouched.
- **U-Boot**: 2024.01, prompt `Realtek> `, `bootdelay=2`.
- **Reset**: the shell's `reboot` works (PSCI via SMC), so reloading does
  not need a power cycle.

## Facts

| what | value | source |
| --- | --- | --- |
| UART0 | `0x9800_7800`, `reg_shift = 2`, 27 MHz | vendor DT; confirmed by `md` (LCR=0x03, IIR=0xc1) |
| GIC | v3: GICD `0xff10_0000`, GICR `0xff14_0000` | vendor DT; confirmed in use |
| timer | EL2 physical, **INTID 26** | see below; 100.7 Hz measured |
| CPU clock | 1500 MHz | U-Boot `bdinfo` |
| DDR | 2666 MT/s (DC0), 3201 MT/s (DC1); 2 GiB (3.9 GiB effective) | U-Boot banner |
| DRAM bank 0 | `0x0004_0000` to `0x7fff_ffff` | `bdinfo` |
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
RTD1619 (non-B) trees from third-party BSPs differ in ways that matter ;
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
  `GPIO_ACTIVE_HIGH`: that flag describes the SoC-side net, and LED2
  reaches its LED through an inverting transistor (Q4) while User_KEY is
  biased high and switches to ground. Verify polarity on the board.
- The USB-serial adapter's device node changes across a board power cycle;
  address it by `/dev/serial/by-id/...`.

## SMP (roadmap M7): one kernel, four cores

`core start <1..3>` brings a core up and it JOINS THE SCHEDULER: it
adopts its own idle thread, arms its own timer, and from then on its
timer interrupt preempts it into whatever work affinity allows.
Verified on silicon with `pin <core>`, which pins a spinner and asks
the scheduler where it ran:

```
thyra> core start 1
core 1: PSCI ON, reported online
thyra> pin 1
spinner is running on c1
```

All four A55s were exercised this way, and `ptest` (16 primitive
checks) passes with the secondaries running. `ps` gains a core column
on SMP images.

How the kernel does it:

- **One big kernel lock**, recursive and held across context switches:
  a thread that blocks hands the critical section to whoever runs next,
  so the lock's depth belongs to the lock, not to a core. Single-core
  boards pay one uncontended atomic swap per critical section, which is
  why every other target still passes 66/66 unchanged.
- **Per-core scheduler state**: current thread, previous, reschedule
  flag and idle thread are per core (slots `0..cores` are the idle
  threads). `pick()` skips threads whose affinity excludes this core or
  that are running on another one.
- **One clock, many timers**: the generic timer is per core, but only
  core 0 advances the kernel tick; every core reschedules on its own
  timer interrupt.
- **The trampoline that makes it work**: a freshly started thread
  inherits the lock from the core that switched to it, so it MUST hand
  it back before running user code. Without that the lock is never
  released, every other core spins forever, and the symptom is a pinned
  thread that is simply never picked up.
- **Per-core GIC frames**: private interrupts (the timer PPI) live in
  each core's own redistributor. A secondary enabling its timer through
  core 0's frame arms nothing and then sleeps forever waiting for it.

Still to come: work stealing / load balancing (threads without affinity
are placed where they first fit), and per-core run queues instead of
one lock.

## SMP bring-up: the PSCI half

All four A55s now run ThyraOS code. `core start <1..3>` asks firmware
(PSCI `CPU_ON`, SMC, per `enable-method = "psci"` in the vendor tree)
to start a core at our secondary entry; the core replays the primary's
MMU on its own 16 KiB stack, installs vectors, wakes its GIC
redistributor and CPU interface, reports itself online and parks in
WFI. `core` shows the evidence, never the intent. What remains for
real SMP is kernel-side: per-core scheduler state, a lock that works
across cores, per-core timer ticks, and placement as affinity.

Four silicon lessons, each of which produced a silent hang:

- **The core index cannot be taken on trust.** This BL31 does not pass
  our PSCI context id through to the entry point, so the value in `x0`
  is firmware's, not ours. A secondary identifies itself by matching
  its own MPIDR against the table the primary published.
- **The MMU config must be replayed, not re-derived**, and nothing may
  run before it: atomics need normal, cacheable memory.
- **A core starting with caches off sees DRAM, not our cache.** The
  primary cleans the whole image (text through bss) to the point of
  coherency before the SMC, or the secondary fetches stale bytes from
  a chainloaded image that never left the primary's cache. The i.MX7's
  "instruction fetch does not snoop L1D", one core further out.
- **A secondary never returns.** Its `x30` is whatever firmware left;
  returning from the entry function jumped to 0. It parks instead.
- (And the trap that cost the most: `CPUECTLR_EL1` is IMPLEMENTATION
  DEFINED and traps at this exception level. Firmware already handles
  coherency; do not touch it.)

## Status

- [x] EL2/VHE boot, own MMU, GICv3, preemptive shell at 100 Hz
- [x] die temperature (`temp`)
- [x] GPIO: `led` and `button` over the shared board contract
- [x] `lsmem`: six DRAM banks
- [ ] `lscore` measured column: the PMU cycle counter reads 0 here
- [ ] SMP across the 4 cores via PSCI (`smc`)
