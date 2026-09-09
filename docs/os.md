# The OS itself

How ThyraOS is put together: the kernel, arch and board layering, the
boot contract, multi-core control, and what porting actually costs.

![The runtime architecture](diagrams/architecture.svg)

Dependency runs downward. The kernel never depends on a driver, a board
or an architecture; it receives what it needs through `BootInfo`, which
each image fills in. That is the rule that keeps one kernel source
running on four instruction sets.

**Drivers are their own layer, and they are the bulk of the code.** A
driver owns its peripheral's registers and nothing else touches them,
which is why the long edge on the right of the diagram runs from the
driver band straight to the peripherals: there is no HAL crate in
between, just plain memory-mapped access. A driver reaches back up into
the kernel for exactly two things, an interrupt registration and a
primitive to signal a waiting task with, and that is the "wake a task"
edge. Four vendor families exist today:

| family | what is in it |
| --- | --- |
| `stm32h7` | 19 modules: GPIO, EXTI, USART, SDMMC, QUADSPI, ADC, DAC, DMA, TIM, I2C, SPI, RNG, RTC, IWDG, CRC, HSEM, plus clock and pin support |
| `xmc4` | 10 modules: SCU, GPIO, USIC-UART, CCU4, FCE, SDMMC, plus clock and pin support |
| `rtd16xx` | GPIO and the die-temperature sensor |
| `imx7` | the UART |

Alongside them sit the chip-independent drivers that several boards
share: the GICv2 and GICv3 interrupt controllers, the 16550 and PL011
UARTs, and `ncring`, the non-coherent ring buffer that carries traffic
between cores that do not share a cache.

The same layering as a directory map, for finding your way around the
repository rather than understanding the system, is
[here](diagrams/repo-structure.svg).

### The path that decides whether it is a real-time system

Everything above exists to serve one path: something happens in
hardware, and the task that was waiting for it runs.

![From interrupt to task](diagrams/interrupt-path.svg)

Both ends of that path are measured on every board and fenced, so a
change that makes either slower fails the suite rather than being
discovered later. The numbers are in [testing.md](testing.md).

## Architecture notes

- **Kernel/arch split**: the kernel is arch-agnostic; each `arch/*` crate
  supplies boot, vectors, timer, and a bundled `SCHED_API` (context switch,
  IRQ masking, stack frames) consumed via `BootInfo`.
- **Two context-switch models** behind one scheduler: direct stack swap
  (aarch64/riscv64, switching inside the IRQ handler tail) and deferred
  PendSV (Cortex-M). Blocking primitives follow a "mark, schedule, retry
  outside the critical section" contract so both models behave
  identically. That loop is written once, in the kernel's `WaitSet`;
  every blocking primitive parks in one, and timed waits sit in the
  same priority-ordered set as the untimed ones.
- **Every vector has a real handler.** No architecture leaves a slot in a
  silent `loop {}`: ARMv7E-M reports unexpected exceptions by name (and
  takes MemManage/Bus/Usage faults as themselves rather than escalating);
  aarch64 names its 16 vector-table entries; riscv64 decodes `scause` into
  a readable cause. An interrupt with no registered handler is reported
  **and masked**: one diagnostic beats a livelock. That policy, the
  handler table, the bracket around a handler and what a tick means
  all live in the kernel's `irq` module; an arch supplies acknowledge,
  end-of-interrupt and its timer's re-arm. CPU policy (VTOR, CCR)
  is established in the first statement of `kmain`, because "whichever
  code runs first" is not a dependency worth having.
- **Fault containment (Cortex-M)**: every task stack has a 256-byte
  no-access MPU guard; MemManage/HardFault handlers run on a dedicated
  stack (a guard-hit SP could lock the core otherwise) and recover by
  rewriting the faulting thread's stacked PC into the thread-exit path;
  the offender dies reported and reaped, everything else keeps running.
  The validation suite's guard-recovery case proves it on every run.
- **Cross-core contract**: everything inter-core (log ring, channels,
  doorbells, the remote shell) bottoms out on some mutually addressable
  RAM. Single-kernel targets degrade gracefully at runtime (peer features
  report their absence; cost: one unused task stack, since compile-time
  capability gating is the known, deferred fix). Multicore chips WITHOUT
  shared RAM would need the channel transport reimplemented over their
  hardware mailbox, deliberately deferred until such a chip exists here;
  everything above `send`/`recv` is already transport-agnostic.
- **Dual-core AMP (STM32H745)**: each core boots its own kernel image
  (M7 = flash bank 1, M4 = bank 2, flashed together). They share SRAM3
  (MPU-mapped non-cacheable): a log ring gives both kernels one console,
  typed `Channel`s carry application traffic, EXTI software-interrupt
  lines 0/1 are the wake doorbells, and the boot handshake sequences
  clock publication before the M4 configures its timers.
- **Clocks (H745)**: 64 MHz HSI boot → 400 MHz M7 / 200 MHz M4 via PLL1
  at VOS1 (direct SMPS), flash wait states, I+D caches. Every wait is
  bounded and falls back to HSI rather than hanging.

## Boards and the device tree

Hardware is described **once, as data**. Every board has a `board.dts`
as the single source of its wiring, compiled by `tools/dtc/` into named
constants and also into a real device tree blob that the image carries,
so the shell's `/sys` shows the same tree the build consumed. A tree
with a typo in it fails the build rather than the boot. A tree may
`/include/` another before its root node, and the include is a layer
rather than a paste: the included tree (a chip fragment with the
CPUs, the internal memories and the peripheral nodes) is parsed
whole, and the board's nodes merge on top of it, same-named
properties taking the board's value, everything else kept. That is
how a board adds its external memory, its pins and its fitted parts
to what the silicon has, and narrows a chip default by naming the
same node again.

![How board.dts becomes constants and a blob](diagrams/board-as-data.svg)

Even the owned-device layer is generated. The tree names its driver
family (`thyra,driver-family`), and `take_led` and `take_button` come
out of the compiler with identical single-ownership semantics on every
board, so a board contributes no Rust at all unless it has something
genuinely unique to add. Three pin dialects are understood: STM32
letter banks (`PB10.7`), numeric ports (`P3.6`, `P1.5.2`), and flat
GPIO indices (`G62`, the RTD16xx style). The Duo S and T3 trees were
migrated from hand-written constants without the board in hand and
still await hardware re-verification.

- `hal::dt` is the vendor-neutral vocabulary: `UartNode`, `PinRef`
  (bank/line/function-select), `MemRegion`. LEDs and buttons are not
  in it: an OS knows pins, and what is soldered to a pin is a board
  fact, so `LedNode`, `ButtonNode` and the generic `Led`/`Button`
  devices live in `bsp/devices`, over two HAL traits that turn a
  `PinRef` into a vendor's owned pin.
- Vendor pin dialects live with the vendor drivers:
  `thyra_drivers::stm32h7::pins` provides `pj(2)`, `pb(10).af(7)`: the
  names the datasheet uses. A future SoC adds its own dialect (e.g. flat
  `gpio(17)` for the RTD1619B); all produce the same neutral `PinRef`.
- The generated board module carries the device-tree constants
  (`CONSOLE`, `SHARED_SRAM` and its layout offsets) and device tables
  named by **silkscreen label** (`LED_NAMES = ["LD6", "LD7"]`), never by
  colour, which no one can verify from code. It also carries **owned
  device singletons**: `take_led(i) -> Option<Led>` enforces single
  ownership, and the returned types are behavioural, so `Led::toggle()`
  knows its own polarity and `Button::wait_press()` hides how the
  vendor wakes on an edge (the DISCO parks on an EXTI semaphore; a
  family without a pin-interrupt driver yet polls at tick rate).
- On Cortex-A targets the intention is to parse the bootloader's
  flattened device tree (`BootInfo::dtb`) into the *same* nodes at
  runtime, so a driver never knows where a node came from. This is not
  done yet. Note that the Duo S cannot supply one anyway, because
  U-Boot's `go` calls the image as `entry(argc, argv)` rather than with
  a device tree pointer; a real one has to be fetched from U-Boot's
  `fdtcontroladdr`.

### Which board is used, and adding a new one

**The image crate is the chip's; the board is its feature.** Each
image (`soc/<chip>/<core>/`, e.g. `soc/stm32h745/m7/`) has one feature
per board that carries the chip, forwarded to `bsp/current`, and the
harness passes the board it was asked for:

```toml
[features]
stm32h745i-disco = ["board-current/stm32h745i-disco"]
```

`bsp/current` is THE board crate for the whole fleet: its build step
compiles the selected board's `board.dts` (cargo exposes the feature
to it), so there are no per-board crates at all. Everything writes
`use board_current as board;` and never names a concrete board. To
bring up a new board:

1. Write `bsp/my-board/board.dts` (the board contract is documented in
   `bsp/current/src/lib.rs`).
2. Add the feature name to `bsp/current` (one line in its Cargo.toml
   and its build.rs board list).
3. Write `bsp/my-board/link-<core>.ld` and, if the board has parts of
   its own, `bsp/my-board/devices.rs`; add the board as a feature of
   the chip's image crates under `soc/<chip>/`, or write those crates
   if the chip is new (linker glue, clocks, console over the board's
   `CONSOLE` node).

The examples are untouched, not even their `Cargo.toml`.

## Multi-core: two different shapes

ThyraOS runs both of the multi-core arrangements an embedded system
meets, and they are genuinely different things rather than two settings
of one thing.

![SMP and AMP side by side](diagrams/multicore.svg)

Under **SMP** one kernel schedules every core from one ready set, so a
thread runs wherever there is room unless affinity pins it. Under
**AMP** each core boots its own kernel image and they meet only through
shared memory. The first is a scheduling problem, the second is a
protocol problem, and conflating them is how people end up with a
scheduler that tries to be a message bus.

### AMP core control (all cores under the RTOS)

On AMP parts every core runs its own kernel instance from one source
tree, and the console core can do to a peer what it can do to itself:

- **Boot gate**: the secondary image holds in its startup until the
  primary writes a magic word into shared SRAM (offsets declared in the
  board's dts). `core stop` closes the gate and soft-restarts the peer
  into it; `core start` reopens it; `core restart` cycles a fresh
  kernel. The soft restart undoes everything a hardware reset would
  (MPU regions, NVIC enables and pendings, PendSV/SysTick pendings,
  CONTROL/PRIMASK); each item on that list was a silicon-found bug.
- **Control channel**: a versioned request/reply protocol in shared
  memory (restart, kill, spawn). Version mismatches are refused;
  servers drain stale requests at boot; senders are bounded so a dead
  peer can never wedge the console.
- **Remote spawn**: `spawn /mnt/<vol>/<app>` streams a loadable app over the
  channel into the peer's own loader (the peer picks the address; the
  sender never knows its memory map); `kill c1 <id>` reaches it there.

## Porting notes (what a new vendor actually costs)

The XMC4700 port needed **zero kernel changes**: a driver family
(`os/drivers/src/xmc4`: SCU, GPIO/IOCR, USIC-UART), a `board.dts`, an
image crate, and one NVIC-table size bump. What it did teach is all now
encoded in the tree:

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

## Flashing mechanics (DISCO)

`cargo xtask run disco` builds both AMP images, verifies the M7 image's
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
