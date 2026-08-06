# Test methodology and results

## Where the method comes from

Certification test suites for safety RTOSes (IEC 61508, DO-178C
artifacts) are proprietary, but their categories are not, and several
public projects encode the same discipline: Zephyr's kernel tests
(written for its IEC 61508 auditable branch), the ESA-funded RTEMS SMP
qualification (open requirements with linked test cases), FreeRTOS's
CBMC proofs, and the Open POSIX Test Suite. ThyraOS's validation suite
implements those categories natively: API contract per primitive
including every error path, robustness under exhaustion, scheduling
determinism, wakeup ordering, priority inheritance, timing with hard
bounds, and soak.

## The harness

`examples/src/suite.rs` (`--example suite`) runs 71 cases at boot and
again on the `suite` shell command, emitting machine-readable lines:

```
SUITE START stm32h745i-disco/m7
TEST 032 mutex-priority-inheritance PASS
SUITE END pass=71 fail=0 total=71
SUITE FAILS 00000000.00000000.00000000.00000000
```

The final line is a compact hex mask of failing test ids: one short
line survives a lossy console far better than sixty long ones (the
DISCO's onboard ST-LINK VCP drops bytes; results merge across repeated
runs keyed by stable test id).

![What the harness does per target](diagrams/test-harness.svg)

`cargo xtask test [target|all]` runs the whole matrix in one command:
QEMU targets boot headless, probe-flashed boards are flashed and
driven over their console, and U-Boot boards are chainloaded over
Y-modem after the harness reaches a `=>` prompt from WHEREVER the
board is (a running ThyraOS gets rebooted into the bootloader, a Linux
getty gets a root login and a reboot, a countdown is caught by CR
spam, a half-open Y-modem receives eight CANs). Absent boards report
SKIP; the exit code reflects the matrix.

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

The suite keeps finding real kernel bugs. In its first days: spawn of a
higher-priority thread did not preempt (fixed: spawns reschedule like
unblocks), the semaphore had no bounded blocking (fixed:
`acquire_timeout`), MPU stack-guard coverage silently ended at slot 7
(fixed: sized from MPU_TYPE), and on the i.MX7 the D-cache was off
entirely (fixed: 4.2x), found by `memlat`, the suite's
dependent-pointer-chase memory probe.

Since SMP landed it has kept earning its keep: writing case 106
immediately exposed a race where a thread spawned and then pinned is
briefly runnable anywhere (fixed: `Task::spawn_on` applies affinity as
part of the spawn), case 105 is the regression test for cross-core
wakeups actually using an IPI, and case 107 caught a 703 ns empty
critical section that SMP had introduced on every target (fixed:
`TPIDR_EL1` for the core index, cached hot hooks). Case 007 had to be
taught that strict priority is a per-core property, because with four
cores a lower-priority thread legitimately runs elsewhere.

Two more came out of simply re-running the matrix. On aarch64 two
stray no-op copies of `unprotect_stack` and `unprotect_range` sat at
module scope in `arch/aarch64/src/lib.rs`, where they silently shadowed
the real implementations re-exported from `imp`: Rust prefers an
explicit item over a glob import without a word of warning, so
`SCHED_API` had been wired to the no-ops and every reaped thread slot
kept its guard page unmapped forever. Nothing failed, which is the
point. And case 106 itself turned out to be flaky, though not in the
way a failure suggests: it sampled `thread_core` a fixed 200 times, and
200 yields on an otherwise idle core can all retire before the
secondary has even taken the IPI, so the run failed on "never seen on
c1" while affinity was working correctly. It now samples against a tick
deadline. The lesson generalizes: **a test that observes another core
must bound its observation in time, never in iterations**, because the
iteration count measures the observer's speed rather than the event
being waited for.

Then re-measuring the DISCO caught the largest regression the suite
has found so far: SMP had put a big kernel lock in the path of every
primitive on a board with one core, costing 7 µs per context switch
for a lock that could never be contended (see below). It had been
sitting there passing every functional test, because nothing about it
was incorrect. That is the case for measuring on every target rather
than the newest one: **a change that is correct everywhere can still
be a regression somewhere**, and only the boards say which.

## Measured real-time metrics

The validation suite (`cargo xtask test all`, tests 100 to 110) measures
these with cycle counters (DWT on Cortex-M, the PMU on Cortex-A,
calibrated against the kernel tick) on every run. The numbers below are
from silicon on 2026-08-05, repeatable run to run to within a few
cycles. Each metric has a hard per-target bound in the suite, set at
roughly 3x the worst observed value: not a promise of the number below,
but a fence that trips the suite if a change regresses the behavior.
QEMU targets run the same tests but their timing reflects the host, so
they get measurement-only fences and no row here.

| Metric | DISCO M7 @400 MHz | XMC4700 @144 MHz | i.MX7D A7 @792 MHz | T3 A55 @1.5 GHz | Duo S C906 @1 GHz |
|---|---|---|---|---|---|
| Context switch | 9.6 µs | 26.5 µs | 3.3 µs | 4.9 µs (cross-core) | 2.9 µs |
| Interrupt latency (worst) | 1.8 µs (NVIC) | 4.4 µs (NVIC) | 0.9 µs (GICv2 SGI) | 0.6 µs (GICv3 SGI) | 0.88 µs (trap only, see below) |
| Critical section (empty) | 1.06 µs | 3.19 µs | 414 ns | 407 ns | 360 ns |
| Jitter under load (worst) | < 1 µs | < 1 µs | < 1 µs | < 1 µs | 1 µs |
| Tick-period deviation | 0 ‰ | 0 ‰ | 0 ‰ | 0 ‰ | 0 ‰ |
| Soak throughput (5 s) | 32 602 iterations | 9 935 iterations | 80 776 iterations | 147 500 iterations | 68 145 iterations |

Every column was measured on its own silicon, on 2026-08-06, on the
current tree. Nothing here is inherited from an older commit. All figures come from debug builds, the profile the
suite runs in.

### What SMP cost the single-core boards

Re-measuring the DISCO after SMP was worth doing, and the result was
bad: a context switch had gone from 4478 to 7523 cycles, 11 µs to
18 µs, on a board with exactly one core running the kernel. An empty
critical section cost 1116 cycles. The DISCO was paying, on every
primitive, for a lock that by construction could never be contended.

| DISCO M7 | pre-SMP | SMP, first cut | after the fix |
|---|---|---|---|
| Context switch | 4478 cyc | 7523 cyc | 5821 cyc |
| Critical section | not measured | 1116 cyc | 512 cyc |
| Soak (5 s) | 38 017 | not measured | 29 800 |

The fix is one branch: a single-core image takes no lock at all, since
masked interrupts already are mutual exclusion when there is only one
core to exclude. `CORES` is written once during `init` and never
again, so the check is a relaxed load, and every lock path consults
the same flag so the lock is either fully live or fully absent. Case
108 now asserts exactly that biconditional, on both kinds of image.

The other two boards then confirmed the pattern independently, each
re-measured with the gate already in place:

| board | context switch, pre-SMP to now | soak |
|---|---|---|
| DISCO M7 @400 MHz | 4478 to 5821 cyc, +30 % | 38 017 to 29 800, -22 % |
| XMC4700 @144 MHz | 4921 to 6734 cyc, +37 % | 11 210 to 8 828, -21 % |
| i.MX7D A7 @792 MHz | 3294 to 4603 cyc, +40 % | 92 499 to 70 820, -23 % |

Three parts, two architectures (Cortex-M7, Cortex-M4, Cortex-A7),
clocks from 144 MHz to 792 MHz, all landing within a few points of
each other on both axes. That is what turns an attribution into a
measurement: a per-dispatch cost that scales with the thread table
rather than with anything board-specific.

The remaining gap to the pre-SMP baseline is real and is not the lock.
About 500 cycles of it is simply that `MAX_THREADS` grew from 12 to 16
to leave room on a four-core board, and `pick` scans the whole table
on every dispatch: measured directly by rebuilding with 12 slots
(5279 cycles, soak 34 302). That is a capacity decision, not an
accident, but it does mean **table size is a real-time cost**, and
one paid hardest by the boards with the least headroom. A runnable
bitmask would make it nearly free and is the obvious next
optimization, now with three boards' worth of evidence behind it. The rest is the SMP-shaped scheduler itself: per-core
current/prev state reached through an index, affinity checked per
candidate, `on_core` bookkeeping.

**What the gate costs the four-core board.** Nothing is free, and the
T3 pays for the DISCO's win: an empty critical section went from 370
to 407 ns and soak from 129 462 to 124 960, about 3.5 %. That is one
extra relaxed load per section, and it is exactly one system-counter
tick at the T3's 27 MHz counter (10 cycles to 11), reproducible to the
cycle across three runs. The first cut cost more, 481 ns, because
`with_irqs_off` tested the flag and then called lock helpers that each
tested it again; splitting the gate from the raw lock operations, so a
section tests once rather than four times, recovered most of it.

The trade is lopsided in the right direction: the DISCO gains 7 µs per
context switch and 25 % of its soak throughput, the T3 loses 37 ns per
critical section. A build-time feature would cost neither, but a
multi-core board that forgot to set it would race silently, and a
runtime load is a cheap price for making that class of bug
unrepresentable. Case 108 would catch it either way, which is the
argument for keeping the check honest rather than clever.

### What the ready bitmask gave back

`pick` now walks a bitmask of Ready slots rather than the whole table,
and the i.MX7 measured it on 2026-08-06, reproducible to the cycle and
to the soak iteration across two runs:

| board | before the bitmask | with it | |
|---|---|---|---|
| i.MX7D context switch | 4603 cyc | 2593 cyc | -44 % |
| i.MX7D soak (5 s) | 70 820 | 80 776 | +14 % |
| T3 context switch | 229 cyc | 133 cyc | -42 % |
| T3 soak (5 s) | 124 960 | 147 500 | +18 % |
| DISCO context switch | 5821 cyc | 3837 cyc | -34 % |
| DISCO soak (5 s) | 29 800 | 32 602 | +9 % |
| XMC context switch | 6734 cyc | 3815 cyc | -43 % |
| XMC soak (5 s) | 8 828 | 9 935 | +13 % |

All four boards, reproducible to the cycle across two runs each. On the
i.MX7 context switch did not merely recover from SMP: at 2593 cycles
it is 21 % below the pre-SMP baseline that SMP had regressed by 40 %.
That is the attribution confirming itself, since the table was being
scanned in full before SMP too, just twelve slots deep instead of
sixteen.

The T3 gains as much despite being the one board the table was grown
FOR: four cores dispatching against one shared ready set means four
cores were each walking sixteen slots. Its soak at 147 500 is 25 %
above the best figure it ever posted with the full-table scan, single
core or four.

**Every single-core board now beats its own pre-SMP context switch
outright**: i.MX7 2593 against 3294 (-21 %), DISCO 3837 against 4478
(-14 %), XMC 3815 against 4921 (-22 %). That is the clearest statement
of what was actually wrong. The full-table scan was always the
dominant cost of a dispatch; SMP only made it visible by adding four
slots to the table, so chasing an SMP regression found a bug that
predated SMP.

Soak is the honest counterweight, and it is worth stating precisely,
because an earlier reading of it here was wrong. Measured against
each board's own pre-SMP figure the residual is not scattered, it is
uniform: DISCO -14 %, XMC -11 %, i.MX7 -13 %. Three parts, two
architectures, one number. That points at a single common cause still
in the mixed-workload path rather than at board-specific noise, and it
is worth finding by measurement: the one guess already tried, spawn's
free-slot scan, was measured and rejected.

Soak recovered less, from -23 % to -13 % against the pre-SMP figure,
which says the remaining cost is not in dispatch. The obvious suspect
was spawn, which scans linearly for a free slot and which soak
exercises every iteration, so that got a bitmask too. **It was the
wrong suspect.** A free-slot mask moved soak by +1.2 % (80 776 to
81 741) and cost 0.8 % on context switch (2593 to 2613 cycles),
reproducible both ways across two runs each, and reverting it restored
both numbers exactly. Nothing in it touches dispatch, so the context
-switch cost was almost certainly code layout moving in the I-cache:
not a cost that can be reasoned about or defended. It was reverted,
and where the remaining soak gap lives is still an open question.

Two attempted optimizations measured as noise on the M7 and are worth
recording as negative results: passing `ArchApi` by reference instead
of copying its nine pointers in `schedule_locked` (which had been a
real win on the T3), and short-circuiting the core-id lookup. Both are
kept because they are strictly less work, but neither moved the DISCO.

Re-measuring the T3 after SMP found a different self-inflicted
regression:

| | 1 core live | 4 cores, first cut | 4 cores, after two fixes |
|---|---|---|---|
| Critical section | not measured | 703 ns | 370 ns |
| Soak (5 s) | 118 000 | 100 846 | 129 462 |

`core_id()` read MPIDR and scanned a table on every critical section,
and `with_irqs_off` copied the whole eight-pointer `ArchApi` struct to
reach three of them. Reading the index from `TPIDR_EL1` and caching
the hot pointers took an empty section from 703 ns to 370 ns and put
soak throughput above its single-core baseline. The context-switch
figure is genuinely higher with four cores because the benchmark's
ping-pong partner now runs on another core: it measures a cross-core
handoff, not a local switch.

Cycle counts behind these: DISCO 3837, XMC 3815, i.MX7 2593 CPU
cycles for a context switch; the T3's 133 is system-counter ticks
(aarch64 measures against CNTVCT rather than a CPU cycle counter), so
compare the microseconds, not the counts. Sub-microsecond paths are
also reported in nanoseconds, which is how the T3's numbers read
exactly: interrupt latency 592 ns worst of 64 tries, an empty critical
section 407 ns. At 27 MHz that counter's resolution is 37 ns, so the
T3's sub-microsecond figures are quantized: 11 ticks, not 11.0.

Every target measures interrupt latency, but **the riscv64 figure is
not measuring the same thing as the other three, and is not comparable
to them.**

The ARM targets raise their interrupt through the controller a real
peripheral would use: the NVIC on Cortex-M, GICD_SGIR on ARMv7-A,
ICC_SGI1R_EL1 on aarch64. Each of those includes the controller's
acknowledge and end-of-interrupt round trip, which every hardware
interrupt pays.

riscv64 raises `sip.SSIP`, which is a *local* interrupt. It never
touches the PLIC, so it measures the kernel's trap dispatch and
nothing else. A real peripheral interrupt on RISC-V additionally costs
a PLIC claim (an MMIO read) and a complete (an MMIO write), neither of
which is in the 0.88 µs above. Read that number as a floor for
interrupt response on this architecture, not as the peripheral figure.

The reason it was written that way no longer applies: when case 102
gained its riscv64 arm there was no PLIC driver, and `sip.SSIP` was
the only interrupt the kernel could raise on itself. The PLIC works
now, on both RISC-V targets, so the measurement should move to it.
Doing that needs a peripheral that can be triggered on demand, and the
obvious candidate is the console UART in loopback: write a byte, it
arrives in the receive FIFO, the PLIC routes it. The awkward part is
that the console's own handler is registered on that line, so the
suite would have to save it, substitute a probe, and restore it, which
needs the arch to expose what is currently registered. That is the
work, and it is not done.

RISC-V has no NVIC pend and no GIC, but S-mode may raise a supervisor
software interrupt on itself by writing `sip.SSIP`, which needs no PLIC
and so works on a board whose external interrupt controller does not
exist yet. Adding it exposed two gaps rather than one: `arch/riscv64`
had no `irq_register` at all, since its trap handler knew only the
timer and treated every other cause as fatal, and both RISC-V boards
were passing a `no_irq_register` stub into `BootInfo`, so the first
attempt registered a handler that was silently never installed.
Registration now refuses an unsupported line loudly instead of
accepting it and doing nothing.

The case count is unchanged at 71, because 102 was always counted on
riscv64; it just reported "skipped: no sw-triggerable irq here" and
passed. A placeholder that passes is the most comfortable kind of gap
to leave in a suite, and the least honest, since the matrix looked
complete while one target measured nothing.

Read the Duo S figure as a bound rather than a precision, for two
reasons. Its timestamp source is the `time` CSR at the platform's
25 MHz timebase, so results are quantized to 40 ns: a worst of 22 ticks
means 22 ticks, not 880 ns to three figures. The T3 has the same
property at 37 ns.

More importantly, **this is the one metric in the table that is not
repeatable run to run.** Over six runs the worst ranged from 13 to 22
ticks, which is 0.52 to 0.88 µs, while the average sat at exactly 8
every single time. Everything else here reproduces to the cycle. The
table quotes the top of that range and the fence is set from it,
because a worst-case number that quietly reports its best observation
is worse than no number. The suite prints the average beside the worst
on every run, and on the Duo S that is 0.32 µs; with a spread this wide
the average carries more information than the worst does.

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
of any `drivers/src/stm32h7` module (plain MMIO, RCC helper,
`thyra_hal` traits, `kernel::irq` for interrupts). The shell doubles as
the driver test bench: `temp`, `now`, `i2cscan`, `crc`, `dmatest`,
`pwm`, `dac`, `date`, `wdg`, `resetcause`, `hsem`, `sdinfo`, `sdread`,
`flashid`, and the path tree: `ls`/`cat`/`fsum` walk one namespace
where `/dev` is the device registry (what came up), `/dt` the device
tree (what exists), and `/mnt` the mounted volumes
(`mount`/`umount`/`mkfs`), with `cd`/`pwd` and relative paths to walk
it all. On the DISCO, `/dt` walks the FDT compiled
from its own `board.dts`, the very tree its consts were generated
from; on QEMU it walks the firmware-passed one. Same view, both
sources.

## Current matrix

Run `cargo xtask test all`; boards that are not plugged in report SKIP
and the rest still run. Last full sweep 2026-08-05:

| target | result | when |
| --- | --- | --- |
| QEMU aarch64 | PASS 71/71 | 2026-08-06 |
| QEMU riscv64 | PASS 71/71 | 2026-08-06 |
| PICO-PI-IMX7 (A7) | PASS 71/71 | 2026-08-06, on hardware |
| XpressReal T3 (A55) | PASS 71/71 | 2026-08-06, four cores live |
| XMC4700 Relax Kit | PASS 71/71 | 2026-08-06, on hardware |
| STM32H745I-DISCO (M7) | PASS 71/71 | 2026-08-06, on hardware |
| Milk-V Duo S | PASS 71/71 | 2026-08-06, on hardware, first automated run |

Three rows carry the commit they were run at, because the ready
bitmask landed after them and it changes dispatch on every target.
Only the i.MX7 has been on real silicon since. Their results are not
invalidated, but they are evidence about the tree they ran on, and a
row that says so is worth more than one that quietly implies
otherwise.

A row says what was actually observed and when, never what is assumed
to still hold: the three Cortex-M/A7 boards last ran before the SMP
kernel changes landed, so their counts are lower and their timing
numbers predate the big kernel lock. Re-running them is one
`cargo xtask test <board>` each.

The Duo S's first automated run found three harness bugs and no
kernel ones, which is roughly what a board that has never been in the
matrix should be expected to find:

- **Its U-Boot prompt is `cv181x_c906#`.** Ending in `#`, it matched
  the Linux root-shell heuristic, so the harness answered a U-Boot
  prompt with `reboot` and rebooted the board out of the exact place
  it was trying to reach. U-Boot detection now runs before the Linux
  heuristics.
- **Its Linux prompt is `[root@milkv-duo]~#`, with no trailing
  space**, so neither `"# "` nor `"$ "` matched and the harness sat
  spamming CR at a shell that was waiting for a command.
- **The `suite` shell command overflowed the shell's stack**, which
  is the one real kernel-side bug of the set. See below.
- **It is slow enough to still be running its boot-time suite when
  the harness attaches.** Asking for a second run on top of the first
  collides with it: the helper task slots are still spawned, so every
  case fails `AlreadySpawned`. The harness now listens first and takes
  the boot run's verdict if it arrives, which is both correct and one
  round cheaper. The faster boards had simply finished in time to hide
  this.

### The suite ran on the wrong stack

`suite` at the shell called `run_all()` directly, so the whole suite
ran inside the shell thread. Both threads have 8 KiB stacks, but they
start from very different places, and the board's own `stacks` command
gave the numbers:

| thread | high water |
|---|---|
| suite (running `run_all` as its top frame) | 6104 / 8192 |
| shell (just serving the prompt) | 5352 / 8192 |

The shell had 2840 bytes left and needed about 6100. It could not fit,
so it walked off the end. On Cortex-M and aarch64 a guard page catches
that and reports the thread by name; riscv64 has no stack guards, so
it corrupted silently and wedged the board.

The fix is that the suite task no longer exits after its boot run. It
waits for a notification, and the shell command wakes it instead of
calling into the suite itself, so a run always happens on the stack
sized for it. Confirmed on the Duo S: `suite` from the shell now
completes 71/71 and reports its metrics.

Worth noting how this survived: **every ARM board's harness sends
`suite` to the shell, so that path is well covered there, and the QEMU
riscv64 target only ever parses the boot run.** The shell path had
never been exercised on riscv64 at all. A bug can hide in the gap
between two targets that are each well tested.

The lossy-console fault also explains why "no verdict" was
uninformative:
silence and mangled output looked identical in the summary line. The
harness now prints what it actually received, or says the console said
nothing at all, and that is what turned a suspected bring-up rot into
a harness race in one run.

Four harness limitations worth knowing:

- U-Boot targets pick the first USB-serial port they find, so with
  several such boards attached the wrong one can be addressed
  (`THYRA_DUOS_TTY` overrides it by hand). Per-platform selection is
  the fix.
- Probe-flashed boards are given a fixed settling delay before the
  suite is driven, because boot-time work (the XMC's clock
  calibration) otherwise perturbs the timing cases.
- The Duo S cannot be recovered by `reboot`: the SG2000's OpenSBI
  build has no SRST extension, so ThyraOS says so and parks the core.
  The harness knows this now (`soft_reboot: false`) and asks for a
  power cycle instead of sending a command that would brick the
  session.
- The i.MX7 cannot be re-run back to back. Its FTDI's DTR/RTS are not
  wired to reset, so once ThyraOS is running there is no way back to
  U-Boot without a physical unplug and replug. A second run in the
  same session reports "no U-Boot prompt", which means the board is
  busy running the image from the first one, not that anything
  failed.

## Case study: the app-pool MPU guard (closed)

Suite case 019 (load, run, kill, reap, reload) faulted reproducibly on
the XMC4700 and nowhere else: `MEMMANAGE FAULT in thread 'suite',
mmfar 0x20003600`, an address inside `loader::APP_POOL`. Three real
bugs, each found by pushing one layer further:

1. App stacks were carved 16-byte aligned, but an MPU guard region is
   256 bytes and must be 256-aligned, so `protect_stack`'s alignment
   fixup armed the guard over the app's own bss. The loader now aligns
   the stack base.
2. Reaped thread slots kept their guards armed. Harmless for static
   task stacks; not for pool memory that gets reused. `ArchApi` gained
   `unprotect_stack`, called from both reap paths.
3. The actual killer: `Loader::feed` zeroes the whole 16 KiB block on
   acquisition, walking straight through wherever the PREVIOUS app's
   guard sat. Slot-based disarming is not enough because the block, not
   the slot, is what changes owner. The loader now calls
   `sched::unprotect_range(block, APP_BLOCK)` before zeroing: whoever
   owns memory clears the guards inside it.

Why only the XMC: 8 MPU regions (the DISCO M7 has 16) and a pool
address where the collision lands. Every M-class board was exposed to
1 and 2; only this one reproduced 3.

Also worth recording: the same session's "lossy console" was a bad USB
port, not the boards. A different port on the same cable gave 5/5
clean command deliveries where the old one mangled `suite` into `sue`.
