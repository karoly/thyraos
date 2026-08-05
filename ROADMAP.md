# ThyraOS Roadmap: platforms and peripherals

Peripheral inventory for all targets: [doc/peripherals.md](doc/peripherals.md).

Principles, learned the hard way on the H745:
1. **Verifiability drives order**: a port isn't done until its board
   answers over its own console; prefer boards whose proof needs no
   external hardware.
2. **Documentation quality is a hard gate**: public TRMs before
   folklore (the RTD1619B's absence of one is why the T3 waits).
3. **Each phase must unlock a kernel capability**, not just add a board.
4. Pin-level facts get verified at bring-up, never assumed (UM2488
   taught us; datasheets are checked when the wires are live).

## Current state

- Kernel: preemptive scheduling, priority inheritance, AMP placement,
  doorbell-driven typed channels, MPU guards + fault recovery, shell
  with command registry (incl. cross-core sessions). `lscore` reports
  the SoC's cores with their clock **measured** against a core-independent
  reference, `lsmem` the memory map, `reboot` a per-platform SoC reset.
- Architectures: armv8-a (aarch64, QEMU), armv7e-m (STM32H745,
  hardware-verified end to end at 400 MHz dual-core), armv7-a (i.MX7D
  Cortex-A7, hardware-verified), riscv64 (QEMU virt *and* SG2000 C906 ;
  one crate, hardware-verified), armv8-a on silicon (RTD1619B Cortex-A55:
  EL2→EL1, own MMU; awaiting a GICv3 driver for interrupts).
- Drivers (stm32h7), all silicon-verified: GPIO, EXTI, USART, RNG, ADC
  (any instance), TIM, PWM, DAC, I2C, CRC, DMA, RTC, IWDG, HSEM, eMMC
  over SDMMC (read + write), QUADSPI (NOR JEDEC id). SPI's own IP still
  awaits a bus device; SPI-class comms are proven via the QUADSPI NOR.
- Filesystem: `thyra-fs`, read-only FAT16/32 with long names over the
  `BlockDevice` trait; host-tested, cross-validated against macOS's FAT
  implementation in both directions, and proven on the DISCO's eMMC
  (shell: `mkfs`/`mount`/`ls`/`cat`/`fsum`). Write support and exFAT
  (SDXC) are open; FAT12 is detected and refused.
- Device tree: `thyra-fdt` parses the firmware-passed FDT in place
  (no alloc, no copies), proven live on both QEMU targets (`dt`,
  `dt ls`, `dt cat`) and against committed QEMU-dumped fixtures.
  This is the M6 groundwork. Phase 2 (the baked path) is live on the
  DISCO: `bsp/stm32h745i-disco/board.dts` is the board's source of
  truth, compiled by `dtc/` (our own dts-subset compiler, host-tested)
  from the board crate's build.rs into the same named consts it always
  exported; the full silicon bench passed unchanged on the generated
  data. One design simplification landed while implementing: the baked
  path needs no xtask flag at all; build.rs is its natural home, so a
  plain `cargo build` works too. The `devtree` field in the platform
  table is deferred to when an A-class board needs a DTB embedded as a
  chainload fallback. Still ahead: migrating the remaining boards'
  consts to dts, and `compatible`-based driver binding via a
  linker-section registry, the same trick `#[task]` uses.
- Primitives beyond the core trio, all QEMU- and silicon-verified via
  `ptest`: event flags, MPMC `Queue`, SPSC `ByteRing` (DMA-ready
  producer seam), software timers (per-image service task; hardware
  comparator backend planned), fixed-block `Pool`, and direct task
  notifications. Plus `thyra-api`: the versioned C-ABI table apps
  call the kernel through (proof app: `app`). And the payoff:
  loadable applications are real. `examples/hello-app` builds as its
  own crate against thyra-api alone, xtask converts the ELF to the
  relocatable TAP2 format, and `kernel::loader` places it at a
  pool-allocated (4 KiB-aligned) base, applies the fixups (word +
  Thumb/A32 MOVW/MOVT + 64-bit kinds), syncs caches through the new
  per-arch BootInfo::sync_code hook and spawns it. Verified on QEMU
  aarch64 and riscv64 and on the DISCO, including loading from the
  FAT volume (mkfs bakes the files until FAT write support lands).
  API v3 adds introspection (sys_info, thread_info with per-thread
  CPU tick sampling new in the kernel, key_read), and `top` uses it:
  a btop-flavoured monitor as a loadable app. There is no run
  command: the shell's command fallback executes programs straight
  off the mounted volumes by name (bare words mean the current
  directory only; explicit paths report their errors), apps carry
  their file name in ps/top, and top hides the idle thread while
  charging it to the total-CPU figure. Apps self-describe their
  nature in the TAP2 header: exporting THYRA_DAEMON marks a
  background service that never holds the console (hello), while
  interactive apps (top) keep it until they exit; trailing `&`
  backgrounds anything. Apps always build --release (they must fit small loader
  pools; hello is ~700 bytes, top ~6 KiB). Remaining from the
  plan: FAT write, and the SVC/MPU unprivileged phase.
- Device model: `kernel::dev`, the registry of what actually came up
  (name, class, block ops as plain fns; no alloc). Subsystems ask for
  a class, not a driver: `mount` takes the first block device. The
  shell's `ls`/`cat`/`fsum` walk one path tree over the three layers:
  `/dev` (registry), `/dt` (device tree; the DISCO embeds an FDT
  compiled from its board.dts, so the view matches firmware-passed
  trees), `/mnt` (mounted volumes, `mount`/`umount`).

## Phase P1: Infineon XMC4700 Relax Kit: the second vendor ✅ DONE

Shell running on silicon over the on-board J-Link VCP (115200 8N1), zero
kernel changes. Parity with the STM32H745 port reached: explicit 144 MHz
PLL bring-up, USIC receive FIFO, and a driver bench (CCU4 µs timebase,
FCE CRC-32, die-temperature sensor) behind the same shell commands.
Follow-ups: ERU pin interrupts (replacing the polled button), VADC,
GPDMA, then CAN/Ethernet.

### Original plan

Cortex-M4F @ 144 MHz: our existing `armv7em` arch runs as-is. The point
is **proving the portability claims**: a new vendor pin dialect
(`P5_9()`-style), `drivers/xmc4/` family (USIC-based UART, CCU4 timers,
VADC), `boards/xmc4700-relax`, a platform crate: with zero kernel
changes expected. Also exercises the single-core degradation contract on
hardware, and forces a second flashing story in xtask (J-Link OB /
probe-rs instead of ST-LINK mass storage).

Deliverable: shell prompt + `temp`-class driver bench on the Relax Kit.

## Phase P2: MilkV DuoS: RISC-V on silicon (the keystone) ✅ DONE

Shell running on a T-Head C906 over UART0, preemptive 100 Hz scheduling,
`arch/riscv64` **unchanged** from the QEMU port: the SoC boots OpenSBI →
U-Boot → S-mode, exactly the QEMU `virt` contract, and the SBI/S-mode
abstraction held on first contact with silicon.

`lscore` measures the C906 at 1050 MHz against a declared 1000: the kind
of gap a hardcoded constant hides. Gotchas (U-Boot's `cv181x_c906#`
prompt, `go` not passing a DTB, SBI SRST missing so `reboot` cannot reset
this SoC, and USB recovery for a blank-eMMC board) are in
[bsp/milkv-duos/README.md](bsp/milkv-duos/README.md).

Follow-ups: PLIC driver + interrupt-driven RX, runtime FDT parsing.

### Original plan

SOPHGO SG2000 (C906 RV64GCV @ 1 GHz). Builds the machinery every
remaining A-class board reuses:

- U-Boot chainload boot path + xtask flash/boot tooling (SD card).
- **PLIC driver** + riscv irq_register (first RISC-V external interrupts).
- **Runtime FDT parser** filling the same `hal::dt` nodes the compile-time
  boards use: the second source the vocabulary was designed for.
- 16550 UART (`reg_shift` finally earns its keep on hardware).

Deliverable: shell prompt on the C906; `hal::dt` nodes parsed from the
DTB U-Boot hands us.

## Phase P3: TechNexion Pico-Pi i.MX7D: heterogeneous AMP, take two: A7 SIDE DONE

`arch/armv7a` is in and **hardware-verified**: the A7 boots over U-Boot
Y-modem chainload to console, vectors, and preemptive 100 Hz scheduling,
with the `application/` task running. Third ARM flavour, zero kernel
changes. Every gotcha is written up in
[bsp/pico-pi-imx7/README.md](bsp/pico-pi-imx7/README.md): the two that
cost the most were `dcache off` silently disabling the **MMU** (making
`LDREX`/`STREX`, and so every kernel atomic, never succeed) and the
secure-vs-non-secure physical-timer PPI (29, not 30).

Remaining for P3: the M4 side (`bootaux`) and the MU mailbox transport.

### Original plan

2× Cortex-A7 (ARMv7-A, 32-bit: a NEW arch crate: aarch32 boot,
vectors, context switch, GICv2 reuse) + 1× Cortex-M4 (existing arch,
new i.MX peripheral family). Unlocks:

- `arch/armv7a`: third ARM flavor, completing the A/R/M story short of
  aarch32-vs-aarch64 unification questions.
- **MU hardware mailbox as a channel transport**: the deferred
  "multicore without relying on shared SRAM" scenario, implemented
  behind the same send/recv surface.
- Cross-ISA AMP: placement/channels between an A7 kernel and an M4
  kernel: the strongest abstraction test yet.

## Phase P4: Arrow Chameleon96: SMP (and the FPGA frontier)

Cyclone V SoC, 2× Cortex-A9. The SMP debut (public TRM, unlike the T3):

- Spinlocks replacing irq-off-only critical sections; per-core state.
- PSCI-less A9 secondary bring-up, SGIs for cross-core scheduling.
- `Placement` graduating to a scheduler affinity mask: one kernel,
  `ps` showing all cores natively.

Stretch frontier: FPGA-defined peripherals: synthesize a device, then
write its ThyraOS driver against a device-tree node we also author.

## Phase P5: XpressReal T3: aarch64 on silicon ✅ DONE (single-core)

`kernel::main` runs to completion on a Cortex-A55: console over UART0 at
460800, U-Boot 2024.01 chainload, EL2→EL1 handoff, and ThyraOS's **own
MMU**. Fourth architecture on silicon.

Two things generalised out of this board and now benefit every aarch64
target: `boot.s` detects `CurrentEL` and drops from EL2, and
`arch/aarch64::init_mmu` builds a flat Normal/Device map instead of
inheriting the bootloader's: without it `LDXR`/`STXR` abort with
"unsupported exclusive access", which is the same class of failure as the
Pico-Pi's `dcache off`.

Preemptive shell on a Cortex-A55 at 100 Hz, with `drivers/gicv3.rs`
(redistributor + `ICC_*_EL1` CPU interface) and ThyraOS's own MMU.

The hard-won lesson: **the exception level decides which arch timer the OS
gets.** U-Boot hands off at EL2 (`boot_jump_linux` →
`armv8_switch_to_el2`), so Linux reports hyp mode and uses
`ARCH_TIMER_HYP_PPI` (INTID 26): the only timer PPI firmware configures
for the normal world. Dropping to EL1 left us asking for PPIs 27/30, which
sit in GIC Group 0 and are unreachable. `boot.s` now stays at EL2 with VHE,
where every `*_EL1` register the kernel writes redirects to its EL2
equivalent, so the kernel needed no changes at all.

Remaining: SMP across the 4 cores via PSCI (`smc`), and `lsmem` data.

### Original plan

4× Cortex-A55. Inherits P2's chainload + FDT machinery and P4's SMP
work; remaining novelty is mining peripheral facts without a TRM
(vendor device tree) and the DISCO-as-UART-bridge hardware path already
built. Ends with SMP ThyraOS on the board that started this project.

## Peripheral tracks (cross-cutting)

- **Near**: RTC, IWDG, HSEM (H745); SPI against a real device; PWM.
- **With P1/P2 boards**: SD/MMC (DuoS boot medium, XMC + C96 have
  slots), Ethernet MAC (XMC4700, C96, DuoS): opens the (far) network
  stack question.
- **Far**: USB device, WiFi/BT over SDIO (DuoS), CAN/EtherCAT (XMC),
  audio (SAI + the already-verified WM8994).

Every driver lands with a shell command or demo that proves it on
silicon, same as the first nine.

## M7 progress: SMP on the T3

Slice 1 DONE (2026-08-05): PSCI secondary bring-up on all four A55s,
verified on silicon (`core start`, `core`). Each secondary replays the
primary's MMU, installs vectors, wakes its GIC interface and parks.
See the board README for the four silent-hang lessons.

Slice 2 DONE (2026-08-05): the kernel half. Big kernel lock (recursive,
handed across context switches), per-core current/prev/resched/idle
state, affinity-aware picking, core-0-only tick with per-core
preemption, and the thread-entry trampoline that hands the lock over.
Verified on silicon: threads pinned to each of the four A55s run there
(`pin`), primitives pass under SMP, and every single-core target is
unchanged at 66/66.

Remaining M7 items, each with the evidence that decided it
(measured on the T3, four cores online, 2026-08-05):

- **Per-core run queues: NOT warranted.** The kernel lock counts its own
  contention (`sched::lock_stats`): 15314 critical sections, 0 of which
  had to wait. Per-core queues would buy nothing measurable and cost a
  migration protocol. TRIGGER for revisiting: a workload where the
  waited/entered ratio becomes material (say 1%), which is what
  `spread` reports.
- **Load balancing: already there.** With one ready list and every idle
  core scanning it, unpinned threads spread by themselves: four
  spinners landed on three different cores with no balancing code
  (`spread` on the T3). Explicit balancing only becomes interesting
  once per-core queues exist, i.e. never, per the point above.
- **MMU memory protection: DONE for the guard half.** aarch64 splits
  the image's 1 GiB block into 2 MiB blocks and those into 4 KiB pages
  on demand, and arms an unmapped guard page at each task stack's base
  (stacks are page-aligned on this arch for exactly that reason). A
  stack overflow now faults instead of corrupting the neighbour, the
  MMU counterpart of the Cortex-M MPU guards. Verified in QEMU: the
  suite's overflow case reaches the guard.
  REMAINING: a guard hit that REPORTS. The guard pages are armed
  (verified: 26 of them at page-aligned VAs, and stacks shorter than
  two pages are correctly left unguarded so a guard never covers live
  stack). A dedicated per-core fault stack and `sched::fault_exit_current`
  are in place, and the sync-fault vector switches SP to that stack
  before saving anything (AArch64 exception entry touches no stack, so
  this is legal and is the same trick armv7em uses). Yet an overflow
  into a guard page still hangs with no report. Two candidates, one
  probe away from being separated: either the unmapping is not taking
  effect (TLB maintenance for the guard page under VHE) or the fault
  path loops before printing. NEXT PROBE: a shell command that reads a
  known-guarded address deliberately: a fault report means unmapping
  works and the suite case's path is at fault; no fault means the
  unmapping is the problem. Superseded earlier note: An EL1 exception runs on the stack that
  just overflowed, so the handler cannot kill just the offending
  thread the way armv7em does. The fix is the standard split: threads
  on SP_EL0, exceptions on SP_EL1 (context switch saves/restores
  SP_EL0, SPSel set accordingly), after which suite case 018 can run
  on A-class too.
  Earlier attempt, for the record: Page
  guards need the image's 1 GiB L1 block split into 2 MiB L2 blocks and
  those into 4 KiB L3 pages. The split alone faults the boot with a
  LEVEL-1 translation fault (esr 0x96000045) once the MMU comes on, so
  the L1 table descriptor is not being accepted as written; the guard
  arming itself never got a fair test. Task stacks also need 4 KiB
  alignment on MMU arches (done in the attempt, cheap on A-class,
  costly on Cortex-M so it must stay arch-conditional). Next session:
  dump the live L1/L2 descriptors from the shell before enabling the
  MMU, rather than reasoning about them.

Superseded scope note (what slice 2 was planned to be): per-core CURRENT and run
state, a cross-core lock (the current `with_irqs_off` assumes one core
touches the scheduler), per-core timer ticks driving preemption, and
`Placement` becoming an affinity mask. That is where "four cores under
one kernel" actually happens.

## Parked: mechanism registry for secondary-core images

The DISCO and pico m4 images share their boilerplate half (BootInfo,
heartbeat, restart-to-vector-base) but differ IN KIND on console
transport (coherent ByteRing vs non-coherent NcRing), boot gate
(shared-memory word vs SRC-held reset) and doorbell (EXTI vs MU,
pending). Collapsing them needs compatible-string mechanism binding
(`console = "thyra,ncring"` selecting among implemented transports),
which is premature with two instances. TRIGGER: the third secondary
core (T3 SMP siblings, the Duo S little C906, or the pico's second
A7); the two current m4 mains become its first test beds.

## Completed milestones (history)

- [x] M0 to M1: workspace; UART hello on QEMU aarch64 + riscv64
- [x] M2: exceptions/traps, GICv2 + SBI timers, 100 Hz tick;
      M2.5 ARMv7E-M port on DISCO hardware
- [x] M3: preemptive scheduler, context switch both models; M3.5 mutex
      with priority inheritance + semaphore + join; M3.6 placement + AMP
      dual-kernel; M3.7 typed cross-core channels; M3.8 NVIC + EXTI
      doorbells (zero-polling IPC); M3.9 stdin + shell; M3.10 cross-core ps
- [x] M4: 400 MHz clocks + caches + coherent IPC (M4.1); drift-free
      timers (M4.2); shell diagnostics (M4.3); MPU stack guards + fault
      recovery (M4.4); HAL + device tree + driver wave (M4.5); board
      facade + rusty board API (M4.6)
- [x] M5.1: second driver wave, all shell-verified on silicon: ADC
      internal channels with factory cal, TIM2 µs timebase + TIM3 periodic
      IRQs, DMA1 M2M with in-driver cache maintenance, CRC, and I2C proven
      against the on-board WM8994 (including the BUSY-gate fix for the H7
      I2C ghost-ACK trap)
- [x] M5.2: third driver wave, all silicon-verified with self-proving
      shell commands: PWM (pad-sampled duty), DAC (on-chip ADC
      loopback), RTC (LSE, survives resets), IWDG + `resetcause`,
      cross-core HSEM, eMMC over SDMMC (CID/EXT_CSD/block reads), and
      the QUADSPI NOR answering its JEDEC id (SPI-class comms against
      a real device). Remaining for later waves: SPI IP against a bus
      device, 8-bit eMMC width, FDCAN/ETH/USB/SAI
- [x] M5.3: `thyra-fs`, a dependency-free read-only FAT16/32 (LFN, MBR +
      superfloppy) over the new `BlockDevice` trait, with eMMC block
      writes and a demo mkfs so the blank eMMC has something to prove
      the reader against. Validated three ways: host tests, macOS's FAT
      driver reading our volume AND our reader walking a newfs_msdos
      volume, and on silicon (`mkfs`/`mount`/`ls`/`cat`/`fsum`, contents
      surviving reboots, a 10 kB multi-cluster file checksummed on
      target matching the host)
- [ ] M6: XpressReal T3: `rtd1619b` platform, U-Boot chainload, runtime
      FDT → `hal::dt` nodes
- [ ] M7: SMP on the T3's 4× A55: PSCI bring-up, spinlocks, placement as
      affinity masks, MMU protection
