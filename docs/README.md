# ThyraOS documentation

ThyraOS is a statically allocated real-time kernel written in Rust with
no external dependencies. One kernel source runs on ARMv7E-M, ARMv7-A,
ARMv8-A and RISC-V, on six boards and two emulators.

## Start here

| you want to | read |
| --- | --- |
| write tasks and use the kernel API | [api.md](api.md) |
| understand how the system is built | [os.md](os.md) |
| connect to a supported board | [boards.md](boards.md) |
| bring up a new board | [os.md](os.md#which-board-is-used-and-adding-a-new-one), then `bsp/README.md` |
| write a program that loads at run time | [apps.md](apps.md) |
| drive the board from its console | [shell.md](shell.md) |
| look up a build feature or a command | [reference.md](reference.md) |
| know what is tested and how fast it is | [testing.md](testing.md) |
| avoid known hardware traps | [tips.md](tips.md) |

## The shape of the system

![Runtime architecture](diagrams/architecture.svg)

Dependency flows downward. The kernel takes everything it cannot know
by itself through `BootInfo`, which each image fills in: the context
switch, the interrupt registrar, the tick, the board tables. That is
what keeps one kernel source portable across four instruction sets.

A driver owns its peripheral's registers, and reaches back into the
kernel for exactly two things: registering an interrupt, and a
primitive to signal a waiting task with.

## Facts you need before writing code

**Allocation.** There is no heap. Every thread, stack, queue and buffer
is a `static` sized at compile time. Nothing can fragment, and no
allocation can fail at run time.

**Limits**, all fixed at compile time:

| limit | value | symbol |
| --- | --- | --- |
| threads per image | 16, including one idle thread per core | `sched::MAX_THREADS` |
| cores per kernel | 4 | `sched::MAX_CORES` |
| priorities | 0 to 255, lower is more urgent; 255 is idle | `sched::IDLE_PRIO` |
| loaded applications | 2 | `loader::MAX_APPS` |
| scheduler tick | 100 Hz | `kernel::timer` |

**Isolation.** There is no virtual memory and no process separation.
Loadable applications share the kernel's address space. Containment is
by stack guard and by the ABI table, not by hardware.

**Stack guards exist on Cortex-M and aarch64 only.** An overflow there
faults, the thread is named and killed, and the system continues. On
ARMv7-A and riscv64 there are no guards and an overflow corrupts
silently. Size stacks with `stacks` at the console, which reports
high-water marks per thread.

**Blocking calls have bounded siblings.** `acquire_timeout`,
`recv_timeout`, `wait_notify_timeout`. No wait is unbounded unless the
caller chooses it.

## Interrupt handling contract

An interrupt handler runs in interrupt context on the core that took
the trap. It must:

1. Acknowledge the peripheral, or a latching interrupt controller will
   re-enter the handler indefinitely.
2. Do the least work that clears the hardware condition, typically
   draining a FIFO.
3. Release a semaphore, push a queue, or notify a thread. The waiting
   thread does the real work.

Register with `irq::register(line, handler)`. Line numbering follows
the target: NVIC line, GIC INTID, or on riscv64 either
`thyra_arch_riscv64::IRQ_SOFT` or `EXTERNAL_BASE + <PLIC source>`.

Measured cost from interrupt to handler entry, worst of 64 samples,
per board: see [testing.md](testing.md#measured-real-time-metrics).

## Verifying a change

`cargo xtask test <target|all>` builds, loads and runs the 71-case
validation suite, and prints a per-target verdict. Absent boards report
SKIP. A target's timing cases carry hard bounds, so a change that slows
a measured path fails the suite rather than being noticed later.
