# ThyraOS

A real-time operating system written from scratch in Rust: no external
dependencies, not even in the proc macros. One portable kernel core runs on
three architectures:

| target | arch | status |
| --- | --- | --- |
| QEMU `virt` | ARMv8-A (aarch64) | all features, CI-style regression target |
| QEMU `virt` | RISC-V (riscv64) | all features, CI-style regression target |
| STM32H745I-DISCO | ARMv7E-M (Cortex-M7 + M4) | **primary hardware target**: 400 MHz, dual-core AMP, everything below verified on silicon |
| XMC4700 Relax Kit | ARMv7E-M (Cortex-M4) | second MCU vendor, hardware-verified: 144 MHz, shell + driver bench over the on-board J-Link VCP |
| Milk-V Duo S | RISC-V (T-Head C906) | first RISC-V silicon: builds, awaiting first boot (U-Boot chainload) |
| [XpressReal T3](https://wiki.xpressreal.io) (RTD1619B, 4× Cortex-A55) | ARMv8-A | planned (M6): U-Boot chainload, runtime device tree, SMP |

Feature highlights, all hardware-verified: preemptive fixed-priority
scheduling with round-robin slicing; blocking mutexes with **transitive
priority inheritance**; counting semaphores; thread lifecycle with join and
slot recycling; **dual-core AMP** with typed cross-core channels woken by
doorbell interrupts (~500 µs CM7↔CM4 roundtrips); task placement by
annotation; an interactive shell with **cross-core `ps`**; MPU stack guards
with **per-thread fault recovery** (a stack overflow kills the offending
thread and reports it; the system keeps running); drift-free periodic
timers; a HAL + compile-time device tree with the first driver wave;
and a from-scratch read-only FAT16/32 filesystem (long file names, MBR
and superfloppy layouts) proven against the DISCO's eMMC on silicon and
against macOS's FAT driver in both directions.

## Quick start

Prerequisites: Rust via rustup (cross targets auto-install through
`rust-toolchain.toml`) and QEMU (`apt install qemu-system-arm
qemu-system-misc`).

```sh
cargo xtask run aarch64 --example shell     # boot in QEMU (ctrl-a x quits)
cargo xtask run riscv64 --example mutex
cargo xtask run disco   --example hal-demo  # build BOTH H745 images, flash
                                            # via the ST-LINK drive, tail console
cargo xtask run xmc     --example shell     # XMC4700 Relax Kit, flashed over J-Link
cargo xtask build all   --example channel   # just build, every target
cargo xtask run disco                       # run YOUR application (application/)
```

Talking to the DISCO afterwards: `picocom -b 460800 /dev/ttyACM0`
(the console rides the ST-LINK's virtual COM port; reconnect after each
flash (the port re-enumerates).

## Repository layout

| path | contents |
| --- | --- |
| `kernel/` | Portable core: scheduler, sync, IPC, timers, console, IRQ service, `#[task]` runtime |
| `arch/aarch64`, `arch/riscv64`, `arch/armv7em` | Boot code, exception/trap vectors, context switch, timers, fault handling |
| `hal/` | Hardware traits (`OutputPin`, `SpiBus`, `BlockDevice`, …) + the device-tree vocabulary (`hal::dt`) |
| `fs/` | Read-only FAT16/32 over any `BlockDevice` (long names included) + a demo-volume mkfs; host-testable (`cargo test -p thyra-fs`) |
| `fdt/` | Read-in-place parser for firmware-passed flattened device trees; host-tested against QEMU-dumped blobs, live behind the `dt` shell command |
| `dtc/` | Host-side dts-subset compiler: a board's `board.dts` becomes its generated `hal::dt` consts at build time (the DISCO builds this way) |
| `bsp/<name>/` | Everything one board needs: its image crate(s) (linker script, clocks, console glue, `BootInfo`) and its board crate (compile-time device tree + owned device singletons) |
| `bsp/current` | The board-selection facade examples and libraries build against |
| `drivers/` | Portable drivers (PL011, 16550, GICv2) + the `stm32h7` family (GPIO, EXTI, USART, RNG, I2C, SPI) |
| `application/` | **Your application**: the one this checkout maintains; ships as a hello template |
| `examples/hello-app/` | A *loadable* application: separate crate, links only `thyra-api`, converted to `hello.tap` and loaded at runtime (never linked into an image) |
| `examples/top-app/` | `top.tap`: a btop-flavoured process monitor as a loadable app; thread table, CPU shares (kernel tick sampling), stack bars, `q` quits |
| `examples/` | The demo suite; one module per example, selected by cargo feature |
| `macros/` | The `#[task]` attribute (hand-rolled parser, zero dependencies) |
| `xtask/` | Build/flash/run automation (`cargo xtask …`) |
| `tools/disco-uart-bridge/` | Standalone firmware turning the DISCO into a 460800-baud USB-TTL adapter for the T3 |
| `doc/` | XpressReal T3 board schematic |

## Writing an application

`use thyra_kernel::prelude::*;` and annotate: no `unsafe`, no manual
stacks, no `extern "C"`, no registration list anywhere:

```rust
use thyra_kernel::prelude::*;

#[task(prio = 2, stack = 4096)]                          // Placement::Any
fn blinky() {
    let mut led = board_current::take_led_green().unwrap();
    let mut every = Periodic::every_ms(250);             // drift-free cadence
    loop { every.wait(); led.toggle(); }
}

#[task(prio = 1, stack = 4096, arg = 7, on = cluster(1))]
fn sensor(id: usize) { /* runs on the other core */ }

#[task(name = "ping", prio = 2, stack = 4096, arg = 0, on = core(0))]
#[task(name = "pong", prio = 2, stack = 4096, arg = 1, on = core(0))]
fn player(me: usize) { /* one fn, two tasks */ }
```

Each `#[task]` expands to a `Task<STACK>` slot (the slot owns its stack;
that's what makes spawning a *safe* API) plus a spawn hook in the
`.thyra_tasks` linker section; the kernel walks the section at boot, so
annotated functions anywhere in the tree simply run. Placements (`any`,
`core(N)`, `cluster(N)`, or any expression returning a `Placement`)
resolve per image on AMP parts and become affinity masks under SMP.

The API underneath, all in the prelude:

- **Scheduling**: `sleep_ms` / `sleep_for(Duration)` / `sleep_until`,
  `yield_now`, `timer::Periodic` (drift-free periodics), `sched::join`,
  `Task::release` for slot reuse, dynamic `Task::spawn/spawn_arg`.
- **Sync**: `Mutex<T>` (RAII guard, transitive priority inheritance),
  `Semaphore` (ISR-safe `release`, the signal-from-interrupt idiom),
  `EventFlags` (wait any/all of a bitmask, ISR-safe `set`), and
  direct task notifications (`sched::notify`/`wait_notify`, the
  lightest one-to-one signal: one word per thread, no object).
- **IPC**: `Channel<T, N>`: typed SPSC ring in a static (same-kernel) or
  shared memory (cross-core), blocking `send`/`recv`/`recv_timeout` woken
  by doorbell interrupts, never polled; `Queue<T, N>` (MPMC, any task
  may send or receive, blocking both ways) within one kernel; and
  `ByteRing<N>` (SPSC byte stream behind the `ByteSource` trait, so a
  DMA-fed ring can replace the software producer without touching
  readers).
- **Timers**: `timer::Periodic` for a task's own cadence, and
  `swtimer::after`/`every`/`cancel` for one-shot and periodic
  *callbacks*, run by a per-image service task at tick granularity (a
  hardware-comparator backend is the planned upgrade path).
- **Memory**: `Pool<BS, N>`: fixed-block allocation from a static
  backing store, ISR-safe `try_alloc`, blocking `alloc`, freed by
  `Drop`. No heap, by design.
- **Application ABI + loader** (`thyra-api`, `kernel::loader`): a
  versioned `#[repr(C)]` function table apps call the kernel through
  without linking it (entry indices double as future SVC numbers), and
  a loader for `.tapp` files: apps are separate crates linked at
  address 0, converted by xtask (ELF relocations distilled to a fixup
  table: word, Thumb/A32 MOVW/MOVT, 64-bit), then loaded ANYWHERE at
  runtime: base picked from a pool, fixups applied, caches synced, the
  app spawned as a task. Proven on every architecture; on the DISCO
  programs on disk ARE
  commands: an unrecognized shell word resolves against the mounted
  volumes and executes (`cd /mnt/emmc0` then `top`; trailing `&`
  backgrounds, `kill` stops), on an MMU-less Cortex-M. `apprun` loads
  an embedded copy, `app` runs the linked-in ABI proof, `ptest`
  self-tests every primitive.
- **Console**: `kprintln!` out, `console::stdin_read()` in (interrupt-fed).
- **Interrupts**: `irq::register(line, handler)`, controller-agnostic.
- **Introspection**: `sched::threads`, `sched::stack_usage`, `sched::kill`.
- **Shell** (kernel feature `shell`): the interactive console with
  builtins (`help`, `ps`, `free`, `kill`, `uptime`, `heartbeat`, `echo`,
  `overflow`); line editing with history and tab completion (command
  names natively; arguments through a pluggable completer, which the
  examples wire to the /dev-/dt-/mnt path tree). Register your own
  commands from any crate with
  `thyra_kernel::command!("name", "help", |args| { ... })`.

## Examples

`--example NAME` picks the application (any example builds on every
target; each module's doc comment states its expected output):

| example | shows |
| --- | --- |
| `hello` | smallest task; `Periodic` 1 Hz; `Any` placement runs one copy per AMP core |
| `pingpong` | one fn as two tasks (stacked `#[task]`), atomics + `yield_now` |
| `multicore` | placement across priorities and cores; a task lands on the CM4 by `cluster(1)` |
| `mutex` | the priority-inversion scenario, survived: watch LOW get boosted past MID |
| `lifecycle` | tasks exit by returning; join; `Task::release` slot recycling |
| `channel` | typed request/response with the worker on the other core; throughput demo |
| `shell` | the kernel shell feature + example commands: cross-core `psall`, `prime <n>` (computed by the CM4), and the driver bench (`temp`, `now`, `i2cscan`, `crc`, `dmatest`, `pwm`, `dac`, `date`, `wdg`, `resetcause`, `hsem`, `sdinfo`, `sdread`, `flashid`) |
| `hal-demo` | GPIO blinky, button → EXTI → semaphore (zero polling), hardware RNG; via the board device tree |

Adding one: drop `examples/src/yours.rs` with `#[task]` fns, add
`mod yours;` (feature-gated) in `examples/src/lib.rs` and a feature in
`examples/Cargo.toml`. Nothing else; the linker-section registry finds
your tasks.

## Your application (`application/`)

The intended workflow: **check out this repository and maintain your one
application in `application/`**; it ships as a hello template: edit its
tasks, add your dependencies to its `Cargo.toml`, and it is what
`cargo xtask run <target>` builds by default. `--example NAME` swaps in a
demo from `examples/` instead (a plain cargo-feature switch on the
platform image; see `application/README.md` for the exact mechanics). The demo
suite stays untouched as reference material alongside your code.

## Boards and the device tree

Hardware is described **once, as data**, and for the DISCO that data
now lives in a `.dts` file: `bsp/stm32h745i-disco/board.dts` is the
single source of the board's wiring, compiled by `dtc/` from the board
crate's `build.rs` into the same named consts the crate always
exported. A typo'd tree fails the build, never the boot; the crate
keeps only the behavioral layer (`take_*` ownership). Remaining boards
still declare consts by hand and can migrate the same way.

- `hal::dt` is the vendor-neutral vocabulary: `UartNode`, `PinRef`
  (bank/line/function-select), `LedNode`, `ButtonNode`, `MemRegion`, with
  `const` builders (`led(..)`, `button(..).active_low()`).
- Vendor pin dialects live with the vendor drivers:
  `thyra_drivers::stm32h7::pins` provides `pj(2)`, `pb(10).af(7)`: the
  names the datasheet uses. A future SoC adds its own dialect (e.g. flat
  `gpio(17)` for the RTD1619B); all produce the same neutral `PinRef`.
- `bsp/<name>/board` is the board: device-tree consts (`CONSOLE`,
  `SHARED_SRAM` + layout offsets) and device tables named by
  **silkscreen label** (`LED_NAMES = ["LD6", "LD7"]`), never by colour
  (which no one can verify from code), plus **owned device singletons**:
  `take_led(i) -> Option<Led>` enforces single ownership, and the
  returned types are behavioral (`Led::toggle()` knows its polarity,
  `Button::wait_press()` hides the whole EXTI → NVIC → semaphore chain).
- On Cortex-A targets the plan is to parse the bootloader's flattened
  device tree (`BootInfo::dtb`) into the *same* nodes at runtime, so
  drivers never know where a node came from.

### Which board is used, and adding a new one

**The image crate is the board choice.** Each image's `Cargo.toml`
(e.g. `bsp/stm32h745i-disco/cm7/`) selects its board on the
`bsp/current` facade:

```toml
board-current = { path = "../../current", features = ["stm32h745i-disco"] }
```

Examples and libraries write `use board_current as board;` and never name
a concrete board; cargo feature unification carries the platform's
selection through the whole graph. To bring up a new board:

1. Write `bsp/my-board/board/` (device tree + `take_*` singletons; the
   board contract is documented in `bsp/current/src/lib.rs`).
2. Register it in `bsp/current` (an optional dependency + feature).
3. Write its image crate under `bsp/my-board/` (linker script, clocks,
   console glue) and point its `board-current` feature at your board.

The examples are untouched, not even their `Cargo.toml`.

## Architecture notes

- **Kernel/arch split**: the kernel is arch-agnostic; each `arch/*` crate
  supplies boot, vectors, timer, and a bundled `SCHED_API` (context switch,
  IRQ masking, stack frames) consumed via `BootInfo`.
- **Two context-switch models** behind one scheduler: direct stack swap
  (aarch64/riscv64, switching inside the IRQ handler tail) and deferred
  PendSV (Cortex-M). Blocking primitives follow a "mark, schedule, retry
  outside the critical section" contract so both models behave identically.
- **Every vector has a real handler.** No architecture leaves a slot in a
  silent `loop {}`: ARMv7E-M reports unexpected exceptions by name (and
  takes MemManage/Bus/Usage faults as themselves rather than escalating);
  aarch64 names its 16 vector-table entries; riscv64 decodes `scause` into
  a readable cause. An interrupt with no registered handler is reported
  **and masked**: one diagnostic beats a livelock. CPU policy (VTOR, CCR)
  is established in the first statement of `kmain`, because "whichever
  code runs first" is not a dependency worth having.
- **Fault containment (Cortex-M)**: every task stack has a 256-byte
  no-access MPU guard; MemManage/HardFault handlers run on a dedicated
  stack (a guard-hit SP could lock the core otherwise) and recover by
  rewriting the faulting thread's stacked PC into the thread-exit path;
  the offender dies reported and reaped, everything else keeps running.
  Try `overflow` in the shell.
- **Cross-core contract**: everything inter-core (log ring, channels,
  doorbells, the remote shell) bottoms out on some mutually addressable
  RAM. Single-kernel targets degrade gracefully at runtime (peer features
  report their absence; cost: one unused task stack, since compile-time
  capability gating is the known, deferred fix). Multicore chips WITHOUT
  shared RAM would need the channel transport reimplemented over their
  hardware mailbox, deliberately deferred until such a chip exists here;
  everything above `send`/`recv` is already transport-agnostic.
- **Dual-core AMP (STM32H745)**: each core boots its own kernel image
  (CM7 = flash bank 1, CM4 = bank 2, flashed together). They share SRAM3
  (MPU-mapped non-cacheable): a log ring gives both kernels one console,
  typed `Channel`s carry application traffic, EXTI software-interrupt
  lines 0/1 are the wake doorbells, and the boot handshake sequences
  clock publication before the CM4 configures its timers.
- **Clocks (H745)**: 64 MHz HSI boot → 400 MHz CM7 / 200 MHz CM4 via PLL1
  at VOS1 (direct SMPS), flash wait states, I+D caches. Every wait is
  bounded and falls back to HSI rather than hanging.

## Porting notes (what a new vendor actually costs)

The XMC4700 port needed **zero kernel changes**: a driver family
(`drivers/src/xmc4`: SCU, GPIO/IOCR, USIC-UART), a board crate, a
platform crate, plus one NVIC-table size bump. What it *did* teach, all
now encoded in the tree:

- **Never trust remembered register maps.** The first attempt had the SCU
  clock-gate register at the wrong offset and the USIC block uniformly 8
  bytes off, so every field landed in its neighbour. Pull the vendor's
  CMSIS header and verify.
- **Establish CPU policy, don't inherit it.** Infineon's boot ROM leaves
  `CCR.UNALIGN_TRP` set, so the unaligned accesses LLVM emits fault
  instantly (ST's ROM leaves it clear). `arch/armv7em` now clears it for
  every board.
- **Measure the clock, don't assume it.** The ROM leaves ~36.6 MHz, not
  the 24 MHz `OFI_FREQUENCY` implies, found by counting kernel ticks
  over 60 s and by scanning host baud rates against a 0x55 stream.
- **Interrupt-driven RX is not optional** on a UART without a receive
  FIFO: the console masks interrupts while printing, and a 1-byte
  receive register drops everything typed during that window.

And from the eMMC (a lesson that took an hours-long soak to appear,
then poisoned every later transfer): **pad configuration is part of the
protocol.** A 25 MHz SDMMC clock through reset-default (low-slew) pads
with no pull on the released DAT/CMD lines worked all morning, then
started desyncing mid-block; and starting a transfer before the
previous one's state machine went fully idle wedges the IP in a state
only an RCC block reset clears. Slew + pulls per the vendor BSP, a
DPSM/CPSM idle wait before every transfer, hardware flow control for
polled drains, and an IP reset in init are all now in the driver.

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

| Metric | DISCO CM7 @400 MHz | XMC4700 @144 MHz | i.MX7D A7 @792 MHz |
|---|---|---|---|
| Context switch | 11 µs (4478 cyc) | 34 µs (4921 cyc) | 17 µs (13908 cyc) |
| Interrupt latency (worst) | 1.7 µs (690 cyc) | 4.4 µs (634 cyc) | not yet measured |
| Jitter under load (worst) | 1 µs | < 1 µs | < 1 µs |
| Tick-period deviation | 0 ‰ | 0 ‰ | 0 ‰ |
| Soak throughput (5 s) | 38 017 iterations | 11 210 iterations | 21 353 iterations |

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

## Flashing mechanics (DISCO)

`cargo xtask run disco` builds both AMP images, verifies the CM7 image's
task-registration section is non-empty, combines them (bank 1 + 0xFF pad +
bank 2), remounts the `DIS_H745XI` mass-storage drive fresh (a stale mount
silently swallows the copy, the "phantom flash"), copies, and confirms
the programmer **consumed** the file before tailing the console. The
ST-LINK resets the target on programming, which also serves as a remote
reset (reflash the same image). Hardware reset: the black B2 button.

## XpressReal T3 (the Cortex-A future)

- Serial console: 40-pin header pin 8 = UART0 TX, pin 10 = RX, 3.3 V,
  **460800 baud**. No USB-TTL dongle? `tools/disco-uart-bridge/` turns the
  DISCO into one (flash `disco-bridge.bin` by drag-and-drop; swap back to
  ThyraOS with `cargo xtask run disco`).
- Boot chain: mask ROM → SPI NOR → bootloader on eMMC. Plan: keep the
  stock chain, chainload from U-Boot (TFTP/SD). Recovery: hold ctrl-q on
  the serial console at power-on (Y-modem, see the wiki's unbrick guide).
- RTD1619B has no public TRM; peripheral facts (16550-family UART with
  `reg_shift = 2`, GIC, timers) come from the vendor device tree in the
  [XpressReal GitHub org](https://github.com/XpressReal).

## Roadmap

The forward plan (four new boards, five phases, what each unlocks) lives
in [ROADMAP.md](ROADMAP.md). Completed milestones:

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
