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
  EL2 with VHE, own MMU, GICv3, and SMP across all four cores), and
  armv6m (STM32L053 Cortex-M0+, hardware-verified). The last is the
  architecture with no load-exclusive pair at all, so every atomic
  read-modify-write in the kernel goes through `thyra_kernel::rmw`,
  which masks interrupts there and is one instruction everywhere else.
- Drivers (stm32h7), all silicon-verified: GPIO, EXTI, USART, RNG, ADC
  (any instance), TIM, PWM, DAC, I2C, CRC, DMA, RTC, IWDG, HSEM, eMMC
  over SDMMC (read + write), QUADSPI (NOR JEDEC id). SPI's own IP still
  awaits a bus device; SPI-class comms are proven via the QUADSPI NOR.
- Storage and programs: a board whose tree says `thyra,root` mounts a
  volume at `/` before the first prompt, with `/dev`, `/sys` and `/mnt`
  reserved over it; a board this kernel cannot yet write a filesystem on
  carries the same littlefs read-only in its image (`thyra,romdisk`).
  Every board that runs a shell has one or the other: the FRDM-MCXN947
  and the XMC4700 on their NOR, the DISCO on its eMMC, and seven boards
  on a romdisk. The l053 is the one exception and has neither, because
  it runs no shell: 8 KiB of RAM does not hold one, let alone a 16 KiB
  app block. Programs are TAP2 images in
  `/bin`, run by typing their name, given the rest of the line as
  arguments and returning an exit status (ABI version 8). A board with
  storage is given them by `cargo xtask apps <board>`, over its console.
  Eight ship: `hello`, `top`, `echo`, `led`, `uptime`, `ps`, `stacks`
  and `kill`. The last three prove the model past the easy cases: `ps`
  builds the every-core view itself, from the core table, where the
  builtin needed a hook the AMP transport registered with the shell.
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
  truth, compiled by `tools/dtc/` (our own dts-subset compiler, host-tested)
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
  loadable applications are real. `apps/hello` builds as its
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
  `/dev` (registry), `/sys` (the device model over the tree; the DISCO embeds an FDT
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
with a project task running. Third ARM flavour, zero kernel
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

## Phase P6: NXP LPCXpresso55S69: the third Cortex-M vendor, and TrustZone silicon

Core 0 boots to the shell with console, GPIO, LEDs and buttons
verified (2026-09-08). The per-peripheral plan, fourteen phases from
the clock tree to the second core and a USB console, each with its
proof and the UM11126 section behind every register claim, is
[bsp/lpcxpresso55s69/ROADMAP.md](bsp/lpcxpresso55s69/ROADMAP.md).

## Phase P7: STEVAL-FKI433V2 on NUCLEO-L053R8: the floor of the range

The smallest machine in this tree, and the fifth architecture. An
STM32L053R8T6: Cortex-M0+ at 16 MHz, 64 KiB of flash and **8 KiB of
RAM**, against 1 MiB and 176 KiB on the FRDM-MCXN947.

Boots, ticks and schedules on silicon (2026-09-11). Release image 22.4 kB
of flash and 6.7 kB of RAM, debug 58.1 kB and the same RAM; both clear
the linker's stack-headroom assert. What the port needed:

- `os/arch/armv6m`, because ARMv6-M has no load-exclusive pair: no
  `fetch_add`, `swap` or `compare_exchange` exist, and the kernel's
  `rmw` seam was built for this part.
- A `tiny` kernel feature. The 8.4 kB static floor does not fit 8 KiB at
  all, so `tiny` scales the thread table to 8 slots, the timer service's
  stack to 1 KiB and the console buffer to 64 bytes.
- No shell and no loadable programs: the shell wants ~40 kB of RAM and
  an app block is 16 KiB. This image runs one task, which is what a
  radio node is.

No MPU, so no stack guards, and `core::fmt` is three frames deep: the
blink task's 1,108-byte high-water mark was learned by watching 512- and
1,024-byte stacks corrupt silently rather than fault. The image prints
that mark once a minute, which on this board is the only warning anyone
gets.

**The S2-LP answers (2026-09-11).** With the shield fitted, the image
reads `part 0x03 version 0xc1` from the radio, which is DS11896's
part number and version and comes back only if the bus, the chip
select, the clock polarity and the shutdown pin are all right at once.
That validates the pin table read out of UM2149 through UM1724, the
0R-link clock on D3 rather than D13, and the SPI master written for the
older IP (`CR1.DFF`, no `CR2.DS`/`FRXTH`). With the shield off the same
image reads 0x00/0x00 and returns rather than hanging.

The shield does not have to come off to debug this board, contrary to
the first bring-up note: attach, reset and flash all work with it
fitted. Only reading memory needs `--connect-under-reset`, and that is
the kernel idling in WFI rather than anything the shield does. What does
not work is fitting the shield to a powered board -- that left the MCU
silent through a soft reset, and only asserting NRST recovered it. See
[bsp/steval-fki433v2/README.md](bsp/steval-fki433v2/README.md).

**And it scans (2026-09-11).** With no second board to talk to, the
image does what one receiver can: it sweeps 64 channels of 27465 Hz
across the 433 MHz ISM band and prints the air as one line, peak and
floor named. The floor lands around -113 dBm, which is thermal noise in
the 26.9 kHz filter plus this part's noise figure, so the number is a
measurement rather than a register that happens to move.

The frequency maths is DS11896 eq. (6) and (7), and the one fact it
needs that no document states is the crystal: UM2149 claims 8 MHz, which
is outside both ranges the part accepts. Three independent readings give
50 MHz, and a PLL lock is not one of them, since the part locks just as
well 17 MHz off. Reasoning in the board README.

**And it transmits (2026-09-11).** The board's purpose: the car's
HomeLink is a learn-and-replay remote and is 433 MHz only, while the
house's door is 868, so the two can never meet and this board goes
between them. B1 sends a PT2262-style fixed-code frame at 433.92 MHz for
the car to learn, and the image listens for the same code and lights
LD2. Because the board is what the car learns FROM, the code is ours to
invent and matches no existing remote.

Both directions use the part's direct modes, which bypass the packet
handler: out of the TX FIFO rather than a GPIO, because the GPIO path is
clocked by the part and would make a 16 MHz M0+ keep time. The rate is
eq. (14)'s jitter-free case, which lands exactly on a 400 us alpha.

Still open: a frame decoded off the air, which one radio cannot prove
against itself, and the radio's four GPIOs and an interrupt on GPIO3.

## Peripheral tracks (cross-cutting)

- **Near**: RTC, IWDG, HSEM (H745); PWM. SPI against a real device:
  DONE, the S2-LP on the l053 (P7), which is also the first ST SPI
  master in the tree for the older IP generation.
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

Cross-core wakeups DONE (2026-08-05): readying a thread now kicks a
core that should take it (GICv3 ICC_SGI1R_EL1 or GICv2 SGIR), instead
of leaving it to notice at its next tick, which on a 100 Hz kernel was
up to 10 ms. Suite case 105 measures exactly that and would fail
without the IPI; case 106 checks affinity is honoured. The T3 also
brings its own cores up at boot now, as an SMP image should.

Still open from the SMP review: `#[task(on = core(N))]` does not
become an affinity mask in SMP images (only the new `Task::spawn_on`
and `set_affinity` pin threads today); cores can start but not stop
(PSCI CPU_OFF plus migrating whatever runs there); and `core_id()`
rescans MPIDR on every critical section where it could read TPIDR_EL1.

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
- **MMU memory protection: DONE.** aarch64 arms an unmapped guard page
  at each task stack's base, an overflow faults on it, the offending
  thread is reported by name and killed, and the system runs on. Suite
  case 018 now runs on A-class as well as Cortex-M (QEMU aarch64
  66/66 with the case live). The rules that made it work, all learned
  the hard way and all documented in arch/aarch64:
  granularity changes happen ONLY with the MMU off (splitting a live
  block needs FEAT_BBM level 2, which the A53/A55 lack; Linux refuses
  to do it without that, and doing it anyway leaves the old block in
  the TLB so the "unmapped" guard still resolves); the fault vector
  switches SP to a per-core fault stack before saving anything, which
  AArch64 permits because exception entry touches no stack; and a
  guard is only armed on stacks with room to spare, since a 4 KiB
  guard out of an 8 KiB stack fires on healthy code (it did, on the
  suite's own thread).

### Follow-ups the DISCO's post-SMP re-measurement opened

- **The lock is now single-core-free (DONE).** SMP had taxed every
  single-core board with an uncontendable big kernel lock: 7 µs per
  context switch on the DISCO. A one-branch gate on `CORES > 1`
  removed it, and suite case 108 asserts the lock is engaged if and
  only if the image is multi-core. See docs/testing.md.
- **`pick` scans a runnable bitmask: DONE.** Measured on the i.MX7:
  context switch 4603 to 2593 cycles, which is 21 % BELOW the pre-SMP
  baseline of 3294, since the table was scanned in full before SMP
  too. Soak 70 820 to 80 776, recovering from -23 % to -13 % against
  pre-SMP. Case 109 guards the mask against drifting from the table.
  The T3 gains as much (-42 % context switch, +18 % soak) despite
  being the board the table was grown FOR: four cores dispatching
  against one shared ready set meant four cores each walking sixteen
  slots. The DISCO (-34 %) and XMC (-43 %) land the same way. EVERY
  single-core board now beats its own PRE-SMP context switch outright
  (i.MX7 -21 %, DISCO -14 %, XMC -22 %), which says the full-table
  scan was always the dominant cost of a dispatch and SMP merely made
  it visible by adding four slots.
- **The remaining soak gap.** Against each
  board's own pre-SMP figure the residual is uniform, not scattered:
  DISCO -14 %, XMC -11 %, i.MX7 -13 %. Three parts, two
  architectures, one number, which points at a single common cause in
  the mixed-workload path. Not spawn's free-slot scan: a free-slot
  bitmask was implemented and measured at +1.2 % soak against -0.8 %
  on context switch (i.MX7, reproducible both ways), and reverted.
  Needs a profile of the soak workload rather than another
  hypothesis.
- ~~**`pick` should scan a runnable bitmask, not the whole table.**~~
  Growing `MAX_THREADS` from 12 to 16 for four cores costs the DISCO
  about 500 cycles per context switch and 12 % of soak throughput,
  measured by rebuilding with 12 slots. Today thread-table capacity is
  a real-time cost; with a bitmask it would be nearly free. All three
  single-core boards show the same residual (context switch +30 %
  DISCO, +37 % XMC, +40 % i.MX7; soak -22 %, -21 %, -23 %), across two
  architectures and 144 MHz to 792 MHz. Highest value optimization
  left, and the best-evidenced.
- **Re-measure after SMP: DONE, all boards.** Every metric column in
  docs/testing.md was taken on its own silicon on 2026-08-05 or
  2026-08-06, with the single-core lock gate in place.
- **T3 re-run: DONE.** 70/70 on 2026-08-06 with four cores live, case
  108 confirming the lock is engaged on the multi-core side. The gate
  costs the T3 one relaxed load per critical section (370 to 407 ns,
  soak down 3.5 %), which buys the DISCO 7 µs per context switch.

### Milk-V Duo S: in the matrix, with one open question

First automated run on 2026-08-06: PASS 71/71, from the board's own
boot-time suite. It found three harness bugs and no kernel ones (its
U-Boot prompt ends in '#' and was read as a root shell, its Linux
prompt has no trailing space, and it is slow enough that asking for a
second suite run collides with the boot one). All three are fixed and
benefit every U-Boot board.

It also found one real kernel-side bug, and the reason it had hidden
is worth keeping: `suite` at the shell ran the suite INSIDE the shell
thread, which has 8 KiB with ~5.3 KiB already spent, against the
~6.1 KiB a run needs. Cortex-M and aarch64 catch that with a guard
page; riscv64 has no stack guards, so it corrupted silently. The
suite task now stays alive and the command wakes it, so a run always
happens on the stack sized for it. Every ARM board exercises the
shell path and QEMU riscv64 only parses the boot run, so the bug sat
in the gap between two well-tested targets.

Metrics are collected: context switch 2.8 us, critical section 360 ns,
soak 68 441, and interrupt latency 0.88 us worst, 0.32 us average, via
a supervisor software interrupt (`sip.SSIP`). Every target in the
matrix now measures interrupt latency.

PLIC: DONE, on both RISC-V targets. Console receive is
interrupt-driven on QEMU riscv64 and on the Duo S; neither runs a
polling task any more, and polling remains only as a fallback for a
board whose PLIC turns out to be unusable.

The Duo S needed one register read at the top of its ISR: its Synopsys
DW APB UART raises a busy-detect interrupt that draining the FIFO does
not clear, and the T-Head PLIC latches sources, so leaving it
unacknowledged gives a handler that never returns. Register-level
detail in bsp/milkv-duos/README.md.

Still open on riscv64:

- **Interrupt latency through the PLIC: DONE.** 2.3 us worst, 0.88 us
  average, so the figure is comparable to the ARM targets rather than
  omitting the controller. The PLIC round trip costs about 0.56 us,
  which the old local-interrupt measurement was hiding.
- **No stack guards**, so an overflow corrupts silently rather than
  faulting. The one real safety gap between this architecture and the
  ARM ones.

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
