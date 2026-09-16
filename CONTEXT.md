# ThyraOS

One kernel source running on five instruction sets. This glossary names the
concepts the kernel, the arch crates and the board images share, so code,
docs and reviews use the same word for the same thing.

## Language

### Scheduling

**WaitSet**:
The set of threads parked on one blocking primitive, woken by priority
rather than arrival order. One WaitSet per mutex, semaphore, event group,
queue direction, pool, byte ring, channel and joinable thread.
_Avoid_: wait queue, waiter mask, waiters list

**Blocking-loop contract**:
The rule every blocking wait follows: mark the thread not runnable,
schedule, leave the critical section, then retry the condition in a fresh
one. Timed waits obey the same rule with a deadline.
_Avoid_: mark-and-poll, sleep-poll, spin-wait

**Tick**:
The kernel's one unit of time, advanced by core 0's timer interrupt at
a fixed rate; every deadline, sleep and time slice counts in it.
_Avoid_: jiffy, systick (that is one board's timer, not the unit)

**Critical section**:
The kernel's unit of mutual exclusion: interrupts masked on this core and,
on a multi-core image, the big kernel lock held. Proven by a token that
cannot be forged outside it.
_Avoid_: lock scope, irq-off region, atomic section

**Direct switch**:
The context-switch model where the stack swap happens in place, from
thread context or the tail of an interrupt handler.

**Deferred switch**:
The context-switch model where scheduling only pends the swap and it runs
when the pending exception fires, after interrupts re-enable.
_Avoid_: PendSV model, lazy switch

### Testing

**Suite transcript**:
The machine-readable lines the validation suite prints on a board and
the harness reads back: one verdict per test, a summary, and the
failing ids as one compact mask.
_Avoid_: test log, console output (that is everything else on the wire)

### Namespace

**Namespace**:
The one path tree a shell walks. Three reserved names sit at the top and
always win a lookup: `/dev` for the device registry, `/sys` for the
board tree, `/mnt` for mounted volumes. Under them, on a board that
declares a root device, is a mounted filesystem holding everything
else.
_Avoid_: VFS, path tree

**Root**:
The volume mounted at `/`, on a board whose tree declares one with
`thyra,root`. It carries `/bin` and anything else the system keeps
between reboots. On a board with storage that volume is on the storage;
on a board with none it is the romdisk. A board that declares neither
has the three reserved names and nothing beneath them.
_Avoid_: rootfs, system partition, C drive

**Romdisk**:
A read-only volume built into the image, for a board this kernel cannot
put a writable filesystem on: the same littlefs as any other volume,
linked in by the build and declared with `thyra,romdisk`. It carries the
board's programs in `/bin`, and refuses to be written like a NOR with
its write-protect pin tied.

"No storage" is the usual reason but not the only one. The Thingy:53 has
a writable NOR and takes a romdisk anyway, because programs reach a
board over its console and that board's console is RTT; the Pico-Pi has
an eMMC this kernel drives read-only. A romdisk is what a board gets
until its own storage can be filled, and the tree says which.
_Avoid_: initrd, ROM filesystem, embedded archive

**Volume**:
A mounted filesystem: FAT16, FAT32 or exFAT on a block device, littlefs
on a flash device. Reachable under `/mnt/<name>`, where the name is the
storage device's registry name, except the root volume, which is named
`root` in the mount table and reachable at `/`.
_Avoid_: partition, drive, disk (that is the device under it)

### Networking

**Link**:
Whatever carries Ethernet frames for the IP stack on a board: a wired
MAC behind a PHY, or the WiFi module once it has joined. The stack sees
one Ethernet device either way.
_Avoid_: interface (that is the IP layer above it), NIC

### Devices

**Board tree**:
The one description of a board's wiring, compiled into constants and a
device tree blob. It says what hardware exists. It includes its chip
fragment and adds to it.
_Avoid_: dts, board config, pin map

**Memory claim**:
A span of memory something has taken, in the kernel's table: the
image's own RAM, a span a board tree set aside, a driver's or a
thread's. Claims never overlap, and a claim that would is refused
naming the holder. A buffer LENT to a block is not a claim; only what
the block takes over is (ADR 0005).
_Avoid_: allocation, reservation (that is one kind), memory owner

**Chip image**:
The binary for one core of one chip (`soc/<chip>/<core>/`): its boot,
clocks, console glue over the board's `CONSOLE` node, peer plumbing
and the `/dev` entries every board with that silicon gets. Selects a
board as a cargo feature. A board's own parts join through its
`devices.rs`, compiled into the board crate as `board::devices`.
_Avoid_: board crate, BSP image, platform crate (that is `os/platform`)

**Chip fragment**:
What one piece of silicon has, described once for every board that
carries it: the cores, the internal memories with their traps, the
peripheral blocks and their interrupt lines, the tree's defaults for
splitting the chip between kernels. Lives with the drivers
(`os/drivers/soc/<chip>.dtsi`); a board tree lays its own nodes over
it.
_Avoid_: SoC dts, chip config, base tree

**SD host**:
The bus controller under an eMMC, SD card or SDIO function: command and
data phases, clock and bus width. The card protocols are written once
above it.
_Avoid_: SD controller (ambiguous with the card), SDIO driver

**Device registry**:
The list of devices that actually came up in a running image, by class
and name, each naming the tree node its driver bound. It says what is
running, and subsystems ask it for a class, never for a driver. It
also records who holds a device that can be held (a pin, a serial
port): the claiming thread and the tick, released on drop or when the
thread dies.
_Avoid_: driver table, /dev list

**Driver files**:
The files a bound driver hangs under its tree node beside the tree's
properties: `driver`, `state`, `owner`, `thread`, `blocks`,
`erase-block`. One fact per file, present only while the fact holds,
stamped with when it began where it has a beginning (ADR 0004).
_Avoid_: sysfs, device attributes, status files

**Flash device**:
A registered storage device seen in its erase-block geometry: blocks
that are erased whole and then programmed, never overwritten in place.
A NOR part registers as both a block device and a flash device; `mount`
prefers the flash view when a littlefs volume is on it.
_Avoid_: NOR (the part, not the role), raw device

**Probed access**:
A read or write of an address that may not answer, through the
arch's fault-tolerant probe (`probe_read32`, `probe_write32`). A bus
fault inside the probe is the probe's answer, reported to the caller,
not a terminated thread. It is how a block whose register map nobody
published gets mapped: word by word, keeping what answers.
_Avoid_: safe read, try-read, peek (that is the shell command)

**MMIO trace**:
A record of every write a piece of code makes into a memory-mapped
window, taken without reading that code: the window is made read-only
in the MPU, each store faults, and the fault handler decodes it,
performs it, logs it and steps past it. How a register map is learned
from a closed driver by observation, which is the licence-clean way.
_Avoid_: bus sniffing (that needs hardware), tracing (too general),
oracle (the run, not the mechanism)

**Default app (init)**:
The one user-facing program the kernel starts after its services are up,
chosen per image: the shell, a GUI shell, or a purpose-built
application. Registered with `default_app!` into the `.thyra_init`
section; distinct from system services, which auto-spawn as `#[task]`s.
_Avoid_: main task, entry point (those are lower-level)

**Filesystem ABI**:
The `fs_*` calls an app makes to list, read and write files under
`/mnt`, over the versioned `extern "C"` ABI table. The kernel exposes
the calls; `platform` installs the implementations through a hook table
and owns the open-file handle pool. Errors cross as a flat [[abierror]].
_Avoid_: VFS, syscall (the latter only once apps are isolated)

**AbiError**:
The flat, frozen `#[repr(i32)]` error every ABI call returns, named
one-for-one with `FsError` plus the generic `Handle`, `Timeout`,
`Version`, `Inval`. The rich `FsError` stays internal and maps onto it
at the boundary. Non-negative is a result; negative is `-(AbiError)`.
_Avoid_: errno, status code
