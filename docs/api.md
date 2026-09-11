# Developer guide: features and API

## Writing an application

`use thyra_kernel::prelude::*;` and annotate: no `unsafe`, no manual
stacks, no `extern "C"`, no registration list anywhere:

```rust
use thyra_kernel::prelude::*;

#[task(prio = 2, stack = 4096)]                          // Placement::Any
fn blinky() {
    // LEDs are taken by index, and named by silkscreen label in
    // `board_current::LED_NAMES`. There is deliberately no
    // `take_led_green`: nobody can verify a colour from code.
    let mut led = board_current::take_led(0).unwrap();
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
- **Application ABI + loader** (`thyra-api`, `kernel::loader`): see
  [apps.md](apps.md) for the full guide to developing loadable
  applications and building an OS image that runs them. In short: a
  versioned `#[repr(C)]` function table apps call the kernel through
  without linking it (entry indices double as future SVC numbers), and
  a loader for TAP2 app images: apps are separate crates linked at
  address 0, converted by xtask (ELF relocations distilled to a fixup
  table: word, Thumb/A32 MOVW/MOVT, 64-bit), then loaded ANYWHERE at
  runtime: base picked from a pool, fixups applied, caches synced, the
  app spawned as a task. Proven on every architecture; on the DISCO
  programs on disk ARE
  commands: an unrecognized shell word resolves against the mounted
  volumes and executes (`cd /mnt/emmc0` then `top`; trailing `&`
  backgrounds, `kill` stops), on an MMU-less Cortex-M. The validation
  suite's loader case loads
  an embedded copy, `app` runs the linked-in ABI proof, `ptest`
  self-tests every primitive.
- **Console**: `kprintln!` out, `console::stdin_read()` in (interrupt-fed).
- **Interrupts**: `irq::register(line, handler)`, controller-agnostic.
- **Introspection**: `sched::threads`, `sched::stack_usage`, `sched::kill`.
- **Shell** (the `thyra-shell` crate): the interactive console with
  builtins (`help`, `heartbeat`, `reboot`, ...); line editing with
  history and tab completion (command
  names natively; arguments through a pluggable completer, which the
  examples wire to the /dev, /sys and /mnt path tree). Register your own
  commands from any crate with
  `thyra_kernel::command!("name", "help", |args| { ... })`.
  `ps`, `stacks`, `kill`, `uptime` and `echo` are builtins only on an
  image with no root: where there is a `/bin` they are programs in it,
  and the `programs` feature takes the linked copies out.

## Limits, and what happens when you hit one

Everything is statically allocated, so every limit is a compile-time
number and every overrun is a value you can handle rather than a
failure you discover in the field.

| limit | value | how it surfaces |
| --- | --- | --- |
| threads per image | `sched::MAX_THREADS` = 16, minus one idle thread per core | `spawn` returns `SpawnError::NoFreeSlot` |
| one `Task` slot, spawned twice | one thread per slot | `spawn` returns `SpawnError::AlreadySpawned`; `release()` after `join` makes it reusable |
| cores per kernel | `sched::MAX_CORES` = 4 | placement on a core the board does not have never matches, so the task does not run |
| loaded applications | `loader::MAX_APPS` = 2 | the loader refuses the third |
| pool blocks | `Pool<BS, N>` is N blocks | `try_alloc` returns `None`; `alloc` blocks until one is freed |
| queue depth | fixed per `Queue` | `try_send` returns the item back; `send` blocks |
| stack per thread | whatever `stack = N` says | overrun hits a guard page and the thread is killed by name, on Cortex-M and aarch64. **riscv64 has no stack guards**, so an overrun there corrupts silently |

That last row is worth reading twice if you are targeting RISC-V. The
`stacks` shell command prints high-water marks per thread and is the
cheapest way to find out how close you are; a real overflow bug found
this way is described in [testing.md](testing.md).

Blocking calls all have a bounded sibling (`acquire_timeout`,
`recv_timeout`, `wait_notify_timeout`) so that no wait is unbounded
unless you chose it to be.

## Examples

`--example NAME` picks the application (any example builds on every
target; each module's doc comment states its expected output):

| example | shows |
| --- | --- |
| `hello` | smallest task; `Periodic` 1 Hz; `Any` placement runs one copy per AMP core |
| `pingpong` | one fn as two tasks (stacked `#[task]`), atomics + `yield_now` |
| `multicore` | placement across priorities and cores; a task lands on the M4 by `cluster(1)` |
| `mutex` | the priority-inversion scenario, survived: watch LOW get boosted past MID |
| `lifecycle` | tasks exit by returning; join; `Task::release` slot recycling |
| `channel` | typed request/response with the worker on the other core; throughput demo |
| `shell` | links `thyra-shell` + example commands: the cross-core `ps` view, `prime <n>` (computed by the M4), and the driver bench (`temp`, `now`, `i2cscan`, `crc`, `dmatest`, `pwm`, `dac`, `date`, `wdg`, `resetcause`, `hsem`, `sdinfo`, `sdread`, `flashid`) |
| `hal-demo` | GPIO blinky, button → EXTI → semaphore (zero polling), hardware RNG; via the board device tree |

Adding one: drop `projects/examples/thyraos/src/yours.rs` with `#[task]` fns, add
`mod yours;` (feature-gated) in `projects/examples/thyraos/src/lib.rs` and a feature in
`images/Cargo.toml`. Nothing else; the linker-section registry finds
your tasks.

## Your project (`projects/`)

The intended workflow: **check out this repository and maintain your one
solution as a project under `projects/`**. A plain
`cargo xtask run <target>` boots the board to a shell; `--example NAME`
builds a named example from `projects/examples/thyraos` (a cargo-feature switch
on the image). The built-in examples and the validation suite stay
untouched as reference material alongside your code.
