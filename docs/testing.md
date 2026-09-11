# Test methodology and results

## Where the method comes from

Certification test suites for safety RTOSes (IEC 61508, DO-178C
artifacts) are proprietary, but their categories are not: they are
visible in the public qualification work around such systems. ThyraOS's
validation suite implements those categories natively: API contract per primitive
including every error path, robustness under exhaustion, scheduling
determinism, wakeup ordering, priority inheritance, timing with hard
bounds, and soak.

## The harness

`projects/examples/thyraos/src/suite.rs` (`--example suite`) runs 72 cases at boot and
again on the `suite` shell command, emitting machine-readable lines:

```
SUITE START stm32h745i-disco/m7
TEST 032 mutex-priority-inheritance PASS
SUITE END pass=72 fail=0 total=72
SUITE FAILS 00000000.00000000.00000000.00000000
```

The final line is a compact hex mask of failing test ids: one short
line survives a lossy console far better than sixty long ones (the
DISCO's onboard ST-LINK VCP drops bytes; results merge across repeated
runs keyed by stable test id). These three line shapes are defined
once, in the `tools/suite-report` crate, which the suite prints through and
`xtask test` parses with; its host tests cover the mask at every word
edge and a torn transcript.

![What the harness does per target](diagrams/test-harness.svg)

`cargo xtask test [target|all]` runs the whole matrix in one command:
QEMU targets boot headless, probe-flashed boards are flashed and
driven over their console, and U-Boot boards are chainloaded over
Y-modem after the harness reaches a `=>` prompt from WHEREVER the
board is (a running ThyraOS gets rebooted into the bootloader, a Linux
getty gets a root login and a reboot, a countdown is caught by CR
spam, a half-open Y-modem receives eight CANs). Absent boards report
SKIP; the exit code reflects the matrix.

## Host tests

`cargo test -p thyra-kernel` runs the kernel's scheduling logic on the
development machine, with no board and no QEMU. The scheduler already
sits behind one seam, `sched::ArchApi`, with one adapter per
architecture; the host tests add a fifth adapter that reports the
deferred-switch model and never swaps a stack. A reschedule therefore
only records that a switch was pended, and a test observes the
decision itself: who is current, who is ready, which state every slot
is in. The blocking-loop contract is exercised one pass at a time
through `WaitSet::step`, so wake order, deadlines, lost-wake windows
and kill-while-parked are all host cases. What stays with the board
suite is everything that needs a real switch or a real clock: context
switch and interrupt latency, tick stability, jitter, the MPU guard.

`cargo test -p thyra-net` runs the TCP client against a scripted peer:
a fake `EthDevice` records what the stack sends and answers it from a
closure, with a per-thread counter for time, so handshakes, resets,
out-of-order segments, FIN and retransmits play out without a wire.

## Test categories

| ids | category |
| --- | --- |
| 001..018 | scheduler (018 stack-guard recovery runs on Cortex-M and aarch64): spawn/join/kill lifecycle, strict priority, preemption on readying, sleep accuracy, yield sharing, notifications, thread-table exhaustion, MPU guard recovery |
| 020..026 | semaphores: counts, blocking wakeup, priority-ordered wakeup, token conservation, timed acquire |
| 030..032 | mutex: contention, and the Mars-Pathfinder priority-inversion scenario with inheritance measured |
| 040..044 | event flags: any/all, consume-on-wait, timeout, wake-all |
| 050..055 | queues: FIFO, capacity, both-direction blocking, MPSC conservation |
| 060..063 | byte rings: order, overflow drop policy, timeout |
| 070..072 | pools: exact exhaustion, refill on drop |
| 080..083 | software timers: one-shot, periodic + cancel, monotonicity |
| 019 | app loader: load, run, kill, reap, reload (block recycling proven) |
| 090..098 | ABI table: version/size, handle-pool recycling, bad handles, out-of-range indices, core table |
| 100..104 | timing: calibration, context switch, interrupt latency (all four architectures), tick stability, jitter under load (numbers below) |
| 105..106 | SMP: cross-core wakeup lands within a tick (it needs the IPI, not the next tick), affinity honoured; skipped on single-core images |
| 107 | the cost of one kernel critical section, the tax every primitive pays |
| 108 | the big kernel lock is engaged if and only if the image is multi-core |
| 109 | the scheduler's ready bitmask still agrees with the thread table after churn |
| 110 | soak: mixed workload with post-run leak/invariant checks; `suite soak` runs a 60 s version |

### Defects the suite has caught

| defect | fix |
| --- | --- |
| spawning a higher-priority thread did not preempt | spawns reschedule like unblocks |
| the semaphore had no bounded blocking | `acquire_timeout` |
| MPU stack-guard coverage ended at slot 7 | region count read from `MPU_TYPE` |
| the i.MX7 booted with the D-cache off | `enable_caches()` at boot, 4.2x on everything |
| a thread spawned and then pinned was briefly runnable anywhere | `Task::spawn_on` applies affinity as part of the spawn |
| an empty critical section cost 703 ns after SMP | core index from `TPIDR_EL1`, cached hot hooks |
| `unprotect_stack` and `unprotect_range` were no-ops on aarch64 | removed two stray module-scope definitions that shadowed the real ones re-exported from `imp` |
| `suite` at the shell overflowed the shell's stack | the suite task serves the command on its own stack |
| the DW APB UART's busy-detect interrupt was never acknowledged | `clear_busy_detect()` at the top of the handler |

Two of those generalize into rules.

**An explicit item shadows a glob import silently.** A module-scope
`pub fn unprotect_stack(_) {}` beside `pub use imp::*` wins over the
re-exported one, with no warning. `SCHED_API` was wired to the no-ops
and every reaped thread slot kept its guard page unmapped. Nothing
failed, because nothing was incorrect.

**A test that observes another core must bound its observation in
time, never in iterations.** Case 106 sampled `thread_core` a fixed 200
times; on an idle core those retire before the secondary has taken the
IPI, so it reported "never seen on c1" while affinity was working. It
samples against a tick deadline now.

## Measured real-time metrics

**The generated figures live in [benchmarks.md](benchmarks.md).** The suite
prints each measurement in one grammar (`MEASURE <name> <value> <unit>`,
shared by the suite and the harness in the `thyra-suite-report` crate),
`cargo xtask test` keeps them per board under `docs/bench/`, and
`cargo xtask report` builds the table. A board's record stays until it is
measured again, which is what lets one table cover boards that are never
all on the bench at once.

The table below is the hand-written snapshot that preceded it: six boards
measured on their own silicon on 2026-08-06, kept because those parts are
not on the bench now and a figure nobody can reproduce today is still the
last thing known about them. New numbers go to `benchmarks.md`, which is
in nanoseconds; this one is in microseconds.

Both profiles are worth measuring and the report keeps them apart. The
suite runs debug by default, which is what makes the bounds comparable
run to run, but debug is not what a product ships: on the FRDM-MCXN947 a
release build switches threads in 1,040 cycles against 5,688, and
dispatches an interrupt in 96 against 959. Measure a board with
`cargo xtask test <board>` and again with `--release`; the two land in
separate records and separate columns.

The validation suite (`cargo xtask test all`, tests 100 to 110) measures
these with cycle counters (DWT on Cortex-M, the PMU on Cortex-A,
`rdcycle` on RISC-V, calibrated against the kernel tick) on every run.
The numbers below are from silicon on 2026-08-06, repeatable run to run
to within a few cycles. Each metric has a hard per-target bound in the suite, set at
roughly 3x the worst observed value: not a promise of the number below,
but a fence that trips the suite if a change regresses the behavior.
QEMU targets run the same tests but their timing reflects the host, so
they get measurement-only fences and no row here; `benchmarks.md` does
carry them, marked, because a regression shows up there first.

| Metric | DISCO M7 @400 MHz | XMC4700 @144 MHz | i.MX7D A7 @792 MHz | T3 A55 @1.5 GHz | Duo S C906 @1 GHz | Amigo K210 @400 MHz |
|---|---|---|---|---|---|---|
| Context switch | 9.6 µs | 26.5 µs | 3.3 µs | 4.9 µs (cross-core) | 2.9 µs | 7.8 µs |
| Interrupt latency (worst) | 1.8 µs (NVIC) | 4.4 µs (NVIC) | 0.9 µs (GICv2 SGI) | 0.6 µs (GICv3 SGI) | 2.3 µs (PLIC) | 2.8 µs (PLIC) |
| Critical section (empty) | 1.06 µs | 3.19 µs | 414 ns | 407 ns | 360 ns | 1.02 µs |
| Jitter under load (worst) | < 1 µs | < 1 µs | < 1 µs | < 1 µs | 1 µs | 1 µs |
| Tick-period deviation | 0 ‰ | 0 ‰ | 0 ‰ | 0 ‰ | 0 ‰ | 0 ‰ |
| Soak throughput (5 s) | 32 602 iterations | 9 935 iterations | 80 776 iterations | 147 500 iterations | 68 145 iterations | 32 229 iterations |

Every column was measured on its own silicon, on 2026-08-06, on the
current tree. Nothing here is inherited from an older commit. All figures come from debug builds, the profile the
suite runs in.

### Two design decisions the measurements settled

**A single-core image takes no big kernel lock.** With one core,
masked interrupts already provide mutual exclusion, so the lock is
uncontendable overhead. `CORES` is written once during `init`, so the
gate is a relaxed load, and every lock path consults the same flag, so
the lock is either fully live or fully absent. Case 108 asserts that
biconditional on both kinds of image.

Cost of getting this wrong, measured on three single-core boards when
the lock was unconditional:

| board | context switch | soak |
| --- | --- | --- |
| DISCO M7 @400 MHz | 4478 to 7523 cyc | 38 017 to 29 800 |
| XMC4700 @144 MHz | 4921 to 6734 cyc | 11 210 to 8 828 |
| i.MX7D A7 @792 MHz | 3294 to 4603 cyc | 92 499 to 70 820 |

The four-core T3 pays one relaxed load per critical section for the
gate: 370 ns to 407 ns, and 3.5 % of soak. Test the flag once per
critical section, not once per lock operation; testing it in
`with_irqs_off` and again inside each lock helper cost 481 ns instead
of 407.

**`pick` walks a ready bitmask, not the thread table.** Table size is
otherwise a per-dispatch cost: growing `MAX_THREADS` from 12 to 16 for
a four-core board cost the DISCO about 500 cycles per context switch,
measured by rebuilding with 12 slots (5279 cycles, soak 34 302).

Result on every board, reproducible to the cycle across two runs each:

| board | context switch | soak |
| --- | --- | --- |
| i.MX7D | 4603 to 2593 cyc, -44 % | 70 820 to 80 776, +14 % |
| XMC4700 | 6734 to 3815 cyc, -43 % | 8 828 to 9 935, +13 % |
| T3 (4 cores) | 229 to 133 ticks, -42 % | 124 960 to 147 500, +18 % |
| DISCO M7 | 5821 to 3837 cyc, -34 % | 29 800 to 32 602, +9 % |

Every single-core board now beats its own pre-SMP context switch:
i.MX7 2593 against 3294, DISCO 3837 against 4478, XMC 3815 against
4921. The full-table scan was always the dominant cost of a dispatch;
adding four slots made it visible.

The mask is the ready set as far as dispatch is concerned, so it must
not drift from the table. Every state change goes through `set_state`,
`set_state_in` or `free_slot`, and `masks_sane()` recomputes the set
from the table for case 109 to compare.

**Open:** soak remains 11 % to 14 % below its pre-SMP figure on all
three single-core boards, uniformly, which points at a single common
cause outside dispatch. A free-slot bitmask for `spawn` was tried and
reverted: it moved soak +1.2 % and cost 0.8 % on context switch.

Cycle counts behind these: DISCO 3837, XMC 3815, i.MX7 2593 CPU
cycles for a context switch; the T3's 133 is system-counter ticks
(aarch64 measures against CNTVCT rather than a CPU cycle counter), so
compare the microseconds, not the counts. Sub-microsecond paths are
also reported in nanoseconds, which is how the T3's numbers read
exactly: interrupt latency 592 ns worst of 64 tries, an empty critical
section 407 ns. At 27 MHz that counter's resolution is 37 ns, so the
T3's sub-microsecond figures are quantized: 11 ticks, not 11.0.

**Every target measures interrupt latency through the controller a real
peripheral would use**, so the five figures are comparable: the NVIC on
Cortex-M, GICD_SGIR on ARMv7-A, ICC_SGI1R_EL1 on aarch64, and the PLIC
on riscv64. Each times a real interrupt from the write that raises it
to the first instruction of a registered handler, through the kernel's
dispatch, including the controller's acknowledge and end-of-interrupt.

On riscv64 there is no way to raise a PLIC source in software, because
pending bits are set by the gateway rather than by writes. The probe
therefore drives a real peripheral: it arms the console UART's
transmit-holding-register-empty interrupt. The transmitter is already
idle, so the condition becomes true the instant it is unmasked. The
console's own handler owns that line, so the suite saves it,
substitutes a probe, and restores it afterwards.

Three constraints on that measurement, each of which produced a wrong
number when violated:

- **The trigger must be faster than the quantity being timed.**
  Sending a byte in loopback measures its serialisation: one character
  at 115200 baud is 86.8 µs, and the measurement duly reported 87.1 µs
  on a board whose latency is 2.3 µs.
- **The transmitter must be idle before each sample**, checked with
  `LSR.TEMT`. A character still in the shift register delays the
  interrupt by a character time; one such sample put the worst at
  82 µs against a 2.1 µs average.
- **The trigger must exist on every target that runs the case.** A
  modem-status toggle in loopback is instant on silicon but QEMU does
  not implement it, so the probe measured nothing. The
  `IRQ_STAMP != 0` guard turns that into a failure rather than a
  plausible number.

The PLIC's claim and complete cost about 0.56 µs on the Duo S: the
trap-only path averages 8 ticks of the 25 MHz counter, the routed path
22.

Read the Duo S figure as quantized rather than precise. Its timestamp
source is the `time` CSR at the platform's 25 MHz timebase, so results
come in 40 ns steps: the worst is 58 ticks and the average 22, which
is where 2.3 µs and 0.88 µs come from. The T3 has the same property at
37 ns. Both are repeatable to a tick across runs.

What these mean in practice:

- **Context switch** is the cost of moving the CPU from one thread to
  another: measured here as a full round trip (notify a higher-priority
  thread, it wakes, runs, and hands control back), divided by two. It is
  the tax on every blocking operation and every wakeup. If a sensor
  thread hands data to a processing thread a thousand times a second,
  this number times two thousand is the scheduling overhead per second.
  It also sets how fine-grained a design can afford to be: at 11 µs you
  can split work into many small cooperating threads; at 1 ms you could
  not.
- **Interrupt latency** is the time from a hardware event (measured by
  software-pending an interrupt line) to the first instruction of the
  registered handler, through the kernel's real dispatch path, worst
  case over 64 tries. This is the floor for how fast the system can
  react to anything external: a byte arriving, a limit switch, a motor
  fault. Nothing the RTOS offers can respond faster than this.
- **Jitter under load** is how much a periodic thread's wakeup time
  wobbles while the CPU is deliberately kept busy (a spinning
  lower-priority hog plus timer churn). A control loop that must run
  every 10 ms actually runs every 10 ms plus or minus this number. For
  motor control, audio, or sampling, jitter matters more than raw
  speed: a fast but wobbly loop is worse than a slower exact one. The
  sub-microsecond results say the scheduler's priority claim holds
  under pressure.
- **Tick-period deviation** is the stability of the kernel's 100 Hz
  heartbeat, measured unloaded against the cycle counter. Every sleep,
  timeout, and software timer is built on the tick, so deviation here
  would silently skew all of them. Zero per-mille means the timer
  hardware and the tick handler add no measurable drift.
- **Soak throughput** is not a latency metric: it is how many rounds of
  a mixed workload (spawn+join, queue traffic, semaphore churn, event
  wait, pool alloc, notification) complete in five seconds, with every
  resource checked for leaks afterwards. Its value is the trend: a
  future change that makes primitives slower or leaks a slot shows up
  as this number falling before anything visibly breaks.

## STM32H7 driver matrix

**Hardware-verified**: GPIO, EXTI, USART, RNG, ADC (die temp + VDDA via
factory calibration, now any instance: ADC3 internal channels or
ADC1/2 pads), TIM (µs timebase + periodic IRQs), PWM (TIM1, duty
self-measured by sampling the pad), DAC (proven by an on-chip
DAC → ADC pad loopback, no wiring), I2C master (the on-board WM8994
answers its ID register: 0x8994), CRC (cross-checked against a soft
implementation), DMA mem-to-mem (with the D-cache clean/invalidate
contract inside the driver), RTC (LSE crystal, time survives reflashes
and watchdog resets), IWDG (starve it and `resetcause` names it),
HSEM (cross-core proof over the remote shell), SDMMC against the
on-board 4 GB eMMC (CID/EXT_CSD/block reads), and QUADSPI reading the
MT25TL01G NOR's JEDEC id: SPI-class comms against real silicon.
**Implemented, awaiting a device**: SPI master (the SPI IP proper).
**Planned**: FDCAN, ETH, USB, SAI, 8-bit eMMC width. Copy the pattern
of any `os/drivers/src/stm32h7` module (plain MMIO, RCC helper,
`thyra_hal` traits, `kernel::irq` for interrupts). The shell doubles as
the driver test bench: `temp`, `now`, `i2cscan`, `crc`, `dmatest`,
`pwm`, `dac`, `date`, `wdg`, `resetcause`, `hsem`, `sdinfo`, `sdread`,
`flashid`, and the path tree: `ls`/`cat`/`fsum` walk one namespace
where `/dev` is the device registry (what came up), `/sys` the device
tree (what exists), and `/mnt` the mounted volumes
(`mount`/`umount`/`mkfs`), with `cd`/`pwd` and relative paths to walk
it all. On the DISCO, `/sys` walks the FDT compiled
from its own `board.dts`, the very tree its consts were generated
from; on QEMU it walks the firmware-passed one. Same view, both
sources.

## Current matrix

`cargo xtask test all`. Boards that are not connected report SKIP and
the rest still run; the exit code reflects the matrix.

| target | result | last run |
| --- | --- | --- |
| QEMU aarch64 | PASS 71/71 | 2026-08-06 |
| QEMU riscv64 | PASS 71/71 | 2026-08-06 |
| STM32H745I-DISCO (M7) | PASS 71/71 | 2026-08-06, hardware |
| XMC4700 Relax Kit | PASS 71/71 | 2026-08-06, hardware |
| PICO-PI-IMX7 (A7) | PASS 71/71 | 2026-08-06, hardware |
| XpressReal T3 (A55) | PASS 71/71 | 2026-08-06, hardware, four cores |
| Milk-V Duo S | PASS 71/71 | 2026-08-06, hardware |

A row records what was observed and when. Metric columns and pass
counts are evidence about the tree they ran on, so re-run a board
before relying on its numbers after a kernel change.

## Harness behaviour and limits

**Reaching the target.** QEMU boots headless. Probe-flashed boards are
flashed and then driven over their console, after a fixed settling
delay so boot-time work (the XMC's clock calibration) does not perturb
the timing cases. U-Boot boards are chainloaded over Y-modem once the
harness reaches a bootloader prompt, which it does from wherever the
board is: a running ThyraOS, a Linux getty, a Linux shell, an autoboot
countdown, or a half-open Y-modem transfer.

**Bootloader prompts vary and must be matched exactly.** The Duo S
uses `cv181x_c906#`, which ends in `#` like a root shell, so U-Boot
detection runs before the Linux heuristics. Linux prompts are matched
on `root@`, on `# ` and `$ `, and on a trailing `#` or `$`, because
`[root@milkv-duo]~#` has no trailing space.

**The suite runs at boot as well as on command.** The harness listens
for the boot run first and uses its verdict if it arrives. Asking a
board that is still running its boot suite for a second run collides
with it: the helper task slots are still spawned and every case fails
`AlreadySpawned`.

**When no verdict parses, the harness prints what it received**, or
states that the console produced nothing. Silence and corruption are
different faults and look identical in a summary line.

Known limits:

- U-Boot targets pick the first USB-serial port found, so with several
  such boards attached the wrong one can be addressed.
  `THYRA_DUOS_TTY` overrides it. Per-platform selection is not
  implemented.
- The Duo S cannot be recovered by `reboot`, because the SG2000's
  OpenSBI has no SRST extension and ThyraOS parks the core instead.
  Its platform entry carries `soft_reboot: false`, so the harness asks
  for a power cycle rather than sending a command that requires one
  anyway.
- The i.MX7 cannot be re-run back to back. Its FTDI's DTR and RTS are
  not wired to reset, so once ThyraOS is running the only route back
  to U-Boot is a physical replug. A second run in the same session
  reports "no U-Boot prompt".

## Test-path coverage gaps

A defect can survive in the gap between two well-tested targets.

`suite` at the shell ran `run_all()` inside the shell thread, which has
an 8 KiB stack with about 5.3 KiB already spent on serving, against the
6.1 KiB a run needs. It overflowed. Every ARM board exercises that path
because their harness sends `suite` to the shell; the QEMU riscv64
target only parses the boot run, so the path had never executed on
riscv64 until a RISC-V board joined the matrix. Cortex-M and aarch64
would have caught it with a guard page; riscv64 has none, so it
corrupted silently.

The suite task now stays alive after its boot run and the shell command
wakes it, so a run always happens on the stack sized for it.

## Stack guards over reusable memory

Case 019 (load, run, kill, reap, reload) exposed three defects in how
MPU guards interact with memory that changes owner. They are recorded
because the same trap applies to any pool-allocated stack.

1. **An MPU guard region is 256 bytes and must be 256-aligned.** App
   stacks were carved 16-byte aligned, so the alignment fixup in
   `protect_stack` armed the guard over the app's own bss. The loader
   aligns the stack base now.
2. **A reaped thread slot kept its guard armed.** Harmless for a static
   task stack, which nothing else will use; not harmless for pool
   memory that is handed to the next app. `ArchApi::unprotect_stack`
   exists for this and is called from both reap paths.
3. **Zeroing a block walks through the previous owner's guard.**
   `Loader::feed` clears the whole 16 KiB block on acquisition.
   Disarming by slot is insufficient, because the block changes owner,
   not the slot. The loader calls `sched::unprotect_range(block,
   APP_BLOCK)` before zeroing: whoever takes ownership of memory clears
   the guards inside it.

Only the XMC4700 reproduced the third: it has 8 MPU regions where the
DISCO M7 has 16, and a pool address where the collision lands. Every
Cortex-M board was exposed to the first two.
