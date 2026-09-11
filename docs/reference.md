---
title: "Reference: optional features and shell commands"
type: reference
status: living
---

# Reference: optional features and shell commands

This document lists what a ThyraOS image can be built with, and what it
can be driven with once it runs. The first part covers the optional
Cargo features, which decide what goes into an image. The second part
lists every shell command in alphabetical order, with the condition
under which it is present.

The two parts are related, because most commands come from a crate that
a feature decides to link. A command that is absent from `help` on a
running board is almost always a feature that was not selected, rather
than a command that failed.

## Part one: the optional features

### How an image is composed

Three choices produce an image, and `cargo xtask` makes all three from
one command line. The first choice is the board, which selects a
hardware description and a board support package. The second is the
application, which is the program the image boots into. The third is
the set of board specific extras, which are the driver demonstration
commands for that particular silicon.

Every build goes through one command, which takes this shape:

```
cargo xtask <build|run|install|test> <board|all> [--release] [--example NAME] [--board-app]
```

With no `--example`, the image boots to the shell. With one, the named
example becomes the application. `cargo xtask test` selects the `suite`
example by itself, so the validation suite is what a test image runs.

### Choosing the board

The `bsp/current` crate carries one feature per supported board, and
exactly one may be selected in a build graph. Selecting two is a
configuration error that the crate's build script reports by name,
because two board descriptions in one image would silently disagree
about every address.

| feature | board |
| --- | --- |
| `stm32h745i-disco` | STMicroelectronics STM32H745I-DISCO |
| `qemu-virt-aarch64` | QEMU virt machine, 64 bit ARM |
| `qemu-virt-riscv64` | QEMU virt machine, 64 bit RISC-V |
| `xmc4700-relax` | Infineon XMC4700 Relax Kit |
| `milkv-duos` | Milk-V Duo S |
| `maix-amigo` | Sipeed MAiX Amigo, Kendryte K210 |
| `pico-pi-imx7` | TechNexion Pico-Pi i.MX7 Dual |
| `xpressreal-t3` | XpressReal T3, Realtek RTD1619B |
| `thingy53` | Nordic Thingy:53 |

### Choosing the application

Every board support package enables the `examples` feature by default,
which links the `thyra-examples` crate. That crate carries one feature
per example, and `cargo xtask --example NAME` turns on the one named.
At most one may be on at a time.

| feature | what the image becomes |
| --- | --- |
| none | The shell, which is the default application. |
| `hello` | The smallest program the system can run, which is one task that counts, prints and sleeps. |
| `pingpong` | Two tasks handing a token back and forth through an atomic, written as one entry function with two identities. |
| `mutex` | Priority inheritance under contention, staged as the scenario that stalled the Mars Pathfinder lander and survived here. |
| `channel` | A requester and a worker exchanging typed messages over two channels, which works within one kernel and across two. |
| `lifecycle` | Tasks that finish, a supervisor that joins them, and the recycling of a slot and its stack afterwards. |
| `multicore` | A task table annotated with placements, where each kernel spawns only the tasks whose placement names it. |
| `shell` | The shell with the kernel self tests and the silicon benches added. |
| `appshell` | The same shell, but loaded as an application through the binary interface rather than linked in. |
| `hal-demo` | The hardware abstraction layer driving the DISCO's own peripherals, which is the board it was written against. |
| `suite` | The validation suite, which `cargo xtask test` selects. |

The `--board-app` flag is separate from `--example`, and currently only
the Pico-Pi has one. It enables that board's `board-app` feature, which
links a showcase application in place of the shell.

### The silicon benches

A bench is a set of shell commands that exercise one part's peripherals.
The `thyra-examples` crate carries one feature per silicon family, and
`cargo xtask` requests the right ones for the board being built, so
these are not normally selected by hand.

| feature | requested by | adds |
| --- | --- | --- |
| `stm32h7-bench` | STM32H745I-DISCO | Commands for the STM32H7 peripherals, and Ethernet through `eth-stm32h7`. |
| `xmc4-bench` | XMC4700 Relax Kit | Commands for the XMC4 peripherals, and Ethernet through `eth-xmc4`. |
| `nrf53-bench` | Thingy:53 | Commands for the nRF5340 peripherals. |
| `rtd16xx-bench` | XpressReal T3 | The die temperature sensor of the RTD1619B. |
| `board-devices` | the three boards above | The `led` and `button` commands, for boards that follow the light and button contract. |

Each bench feature also depends on the `shell` example, because the
commands live in the shell module of the examples crate. A board built
without `--example shell` has none of them.

### Connectivity

The `thyra-platform` crate keeps its network support behind features, so
an image for a board with no network never compiles a network stack.

| feature | effect |
| --- | --- |
| `eth-stm32h7` | The Ethernet controller bring up for the STM32H7, plus the generic `net`, `ntp`, `http` and `speedtest` commands and the background network task. |
| `eth-xmc4` | The same, for the XMC4 Ethernet controller. |
| `eth-imx7` | The i.MX7's own Ethernet controller. Unlike the two above it may be selected alongside `wifi-bcm43xx`, because the Pico-Pi has both a socket and a radio; which one carries traffic is then decided when the link comes up rather than when the image is built. |
| `wifi-bcm43xx` | The internet protocol stack over a Broadcom BCM43xx wireless module that the image attaches at boot. The Pico-Pi requests this. |

### The kernel, the architectures, the filesystem and the graphics

These features tune one crate rather than composing an image.

| crate | feature | effect |
| --- | --- | --- |
| `thyra-kernel` | `big-apps` | The application arena grows to 512 KiB, for boards with memory to spare. The Pico-Pi requests it. |
| `thyra-arch-armv7em` | `v8m` | Builds for ARMv8-M mainline parts such as the Cortex-M33. Everything in the port is compatible except the memory protection unit, whose register format differs, so the stack guards become inert until a backend for it exists. The two Thingy:53 images request it. |
| `thyra-arch-riscv64` | `m-mode` | Builds for a part that implements machine and user mode only, with no supervisor interface underneath. The MAiX Amigo requests it. |
| `thyra-fs-fat` | `exfat-upcase-ram` | Holds the whole exFAT upper case table, which is 128 KiB, in memory per mounted volume instead of walking the compressed table on disk for every character outside the ASCII range. No board requests it today. |
| `thyra-gui` | `ttf`, `widgets` | Font rendering and the widget set. Both are on by default. |

## Part two: the shell commands

### Where a command comes from, and when it is present

A command registers itself by placing an entry in a linker section, and
the shell walks that section. Nothing maintains a list, so a command is
present exactly when the crate that defines it is linked into the image.
The `help` command prints what is actually there, and is the authority
for a given build.

Four sources between them provide every command:

1. The `thyra-shell` crate provides the commands that need nothing but a
   kernel. Any image with a shell has them.
2. The `thyra-platform` crate provides the file and device namespace,
   the cross core management commands, and the network commands. Its
   commands are present only in an image that references the crate,
   which is not the same as depending on it. A linker takes an object
   out of a library only when a symbol in it is referenced, so a
   dependency that nothing names contributes nothing. The shell example
   references it, and so does any board support package that uses it
   directly. This is why an image built without `--example shell` can
   lack the file commands on one board and have them on another.
3. The `thyra-examples` crate provides the kernel self tests and the
   silicon benches, under the `shell` example and the bench features.
4. A board support package provides the commands for its own board, and
   those exist nowhere else.

### A command is a verb, and a device is read with `cat`

Two different questions used to be asked the same way. "What is this
part doing?" is a reading, and it is interesting for every device;
"start this, join that, change this clock" is an action. Only the
second needs a word of its own.

So every device a board brings up appears in `/dev`, whether or not it
stores bytes, and `cat /dev/<name>` prints what it is followed by what
it is doing: `cat /dev/eth0` gives the clock gates, the link and the
negotiated speed, `cat /dev/wlan0` gives the association, `cat
/dev/rng0` draws twice from the random generator, `cat /dev/pmic0`
gives the supply rails. The commands that used to do those four things
on the Pico-Pi (`phy`, `wifi status`, `caam`, `pmic`) are gone. This is
ADR 0003.

`ls /dev` is therefore the list of what came up, and `ls /sys` stays the
list of what the hardware description says exists. The two differ
exactly where a driver failed, which is the useful reading.

The table below gives the condition in the "present when" column. Where
one name has several implementations, the row describes each, because
the same word does a different thing on a different board.

### The commands, in alphabetical order

| command | present when | what it does |
| --- | --- | --- |
| `app` | `--example shell` | Runs the application that is built into the image, by handing it the binary interface table directly. It proves the table without a loader in the way. |
| `board` | Pico-Pi with `--board-app` | Prints the board's features and a live status line from the showcase application. |
| `button` | a bench board with `board-devices` | Reads a button by number or by name, and prints its state. |
| `cat` | the platform crate | Prints a file, a device, or a node of the hardware description. For a device it prints what the device is, and then what it is doing right now: a link's speed, a generator's output, a rail's voltage. |
| `cd`, `pwd` | the platform crate | Changes the working directory, and prints it. Relative paths and `..` both work. |
| `colorcycle` | Thingy:53 with `nrf53-bench` | Turns a five second hue sweep on the three colour light on or off. |
| `connect` | the platform crate | Opens a shell session on the peer core, tunnelled over shared memory. Typing `exit`, or pressing Ctrl-D, closes it and returns to the local shell. |
| `core` | Pico-Pi, XpressReal T3, and `--example shell` on the DISCO | Controls the peer core's lifetime. On the Pico-Pi and the DISCO it starts, stops and restarts the companion microcontroller. On the T3 it starts a secondary application core by number, or reports their state. |
| `cp`, `mv`, `rm` | the platform crate | Copies, moves and deletes. Each takes `-r` to work on a whole tree. A move within one volume renames in place, and a move across volumes copies and then deletes. |
| `cpufreq` | Pico-Pi | Prints the measured and configured core clock, the supply voltage feeding it, and the operating points. Given a number in megahertz, it moves to that operating point, sequencing the supply around the clock change. |
| `crc` | `--example shell` with `stm32h7-bench` or `xmc4-bench` | Checks the hardware checksum unit against a software implementation of the same function. |
| `dac` | `--example shell` with `stm32h7-bench` | Drives the digital to analogue converter and reads the result back through the analogue to digital converter, so the two check each other. |
| `date` | `--example shell` with `stm32h7-bench` | Prints the real time clock's calendar, and sets the time or the date when given one. |
| `df` | the platform crate | Prints the size, the used space and the free space of every mounted volume. |
| `dmatest` | `--example shell` with `stm32h7-bench` | Copies 64 KiB with the direct memory access controller and verifies the result. |
| `dt` | the platform crate | Lists or prints the hardware description that the firmware passed, which is what the board says exists as opposed to what came up. |
| `echo` | any shell | Prints its arguments. It is a program in `/bin` on an image that has a root to keep it in, and a linked command on one that does not: a board with no filesystem could otherwise never be given it back. `apps/shell`, the shell that runs as an application, keeps its own for the same reason. |
| `eth` | `--example shell` with a bench that has Ethernet | Reads the Ethernet physical layer chip over its management interface, and reports its identity, its link state and the negotiated mode. |
| `exit` | any shell | Closes the shell session. The next byte on the console opens a new one. |
| `flashid` | Thingy:53, and `--example shell` on the DISCO | Reads the identity of the on board flash memory and prints the manufacturer and device it names. On the XMC4700 this is `cat /dev/flash0`. |
| `fsum` | the platform crate | Prints a checksum of a file, which is how a copy is checked against its original. |
| `gui` | `--example shell` with `stm32h7-bench` | Draws the widget set on the panel and follows the touchscreen until the on screen exit is pressed. |
| `heartbeat` | any shell | Turns a periodic liveness message on or off. |
| `help` | any shell | Lists every command in this image with its one line description. It is the authority on what a given build contains. |
| `hsem` | `--example shell` with `stm32h7-bench` | Takes and releases the hardware semaphores that the two cores of the part share. |
| `http` | a connectivity feature | Fetches a page over the hypertext transfer protocol and prints the body. |
| `i2cscan` | `--example shell` with `stm32h7-bench` | Scans the two wire bus and prints the addresses that answer. |
| `kill` | any shell | Terminates a thread by the number `ps` gives it. With a leading core name it reaches a thread on a peer core; naming a core that shares this kernel is refused, because thread numbers are kernel-wide and the core name would select nothing. The idle thread and the caller's own are protected in the kernel, so a program cannot end the system by mistyping a number. A program in `/bin` where there is one, a builtin otherwise. |
| `lcd` | `--example shell` with `stm32h7-bench` | Paints colour bars through the graphics accelerator and checks the scan out. |
| `led` | any board with lights | Turns a light on or off, by number or by the name printed on the board next to it. With no argument it lists what this board has. It is a program in `/bin`, which is why it is there on a default image: it asks the device registry what lights exist rather than being told at build time. A bench board with `board-devices` also carries a linked command of the same name, which shadows the program and can additionally toggle. |
| `ls` | the platform crate | Lists a directory of the namespace, which covers the devices, the hardware description, the mounted volumes and the files in them. |
| `lscore` | any shell | Prints the cores of the part with the architecture, the declared clock and the **measured** clock of each. A core this kernel schedules on is measured by a thread pinned to it; a core running its own kernel is asked over shared memory. |
| `lsmem` | any shell | Prints the memory map with the kind, the size and the documented speed of each region. |
| `memlat` | `--example suite` | Measures the latency of a dependent read over an address range, in cycles per access, which is how a cache or a mapping change is shown to have worked. |
| `mkdir`, `rmdir` | the platform crate | Creates a directory, and removes an empty one. |
| `mkfs` | the platform crate | Formats a device, destroying what is on it, which is why it requires the word `yes`. It writes littlefs on a flash device and otherwise a file allocation table volume sized to the device. |
| `mmu` | Pico-Pi | Prints the translation tables this core is running on, read back from the hardware rather than from what the code believes it set, and names the memory attributes of the block holding the kernel and of the window shared with the companion core. |
| `mount`, `umount` | the platform crate | Mounts a storage device under the mounted volumes directory, and unmounts it by name. |
| `mu` | Pico-Pi, both images | Prints this core's side of the messaging unit, which is the doorbell between the two processors, together with the number of doorbells it has taken. On the main processor `mu ring` rings the doorbell and `mu ack` acknowledges on the other side's behalf, both for bring up. |
| `net` | a connectivity feature | Brings the network up by the dynamic host configuration protocol, reports its state, and can print the packets it sees. On a board with more than one link, `net eth` and `net wifi` name which to use, and a bare `net` prefers the socket when a cable is carrying. A link already up is left alone. |
| `now` | `--example shell` with `stm32h7-bench` | Prints the microsecond timebase, which is the clock the measurements use. On the XMC4700 this is `cat /dev/timer0`. |
| `ntp` | a connectivity feature | Asks a time server for the time and sets the real time clock from it, in coordinated universal time. |
| `peek`, `poke` | the platform crate | Reads words of memory, and writes one. Neither checks anything: a bad address ends the shell thread. |
| `pin` | XpressReal T3 | Runs a busy thread pinned to one core, and reports the core the scheduler actually put it on. |
| `prime` | the platform crate | Asks the worker core whether a number is prime, and reports both the time the worker spent and the round trip, which is how the cost of the cross core path is measured. |
| `ps` | any shell | Prints the thread table with the state, the priority and the core of each thread. On a board with a peer core it asks that core for its table too. As a program it works out which cores share this kernel and which run their own from the cluster in the core table, so the four cores of an SMP machine list once, and a separate kernel is asked over the board's transport. A program in `/bin` where there is one, a builtin otherwise. |
| `ptest` | `--example shell` | Runs the kernel primitives against themselves, covering the timers, the events, the ring, the queue, the pool and the notification path. |
| `pwm` | `--example shell` with `stm32h7-bench` | Sets a pulse width from nought to a hundred per cent and measures the result on the part itself. |
| `reboot` | any shell | Resets the part through the board's reset hook. On a secondary core of a multiple kernel board it restarts only that core's image. |
| `resetcause` | `--example shell` with `stm32h7-bench` | Prints why the part last reset, and clears the recorded cause when asked. |
| `sddiag` | XMC4700, DISCO | Exercises the card or the embedded storage under load, reporting progress. The XMC4700 form soaks a number of blocks; the DISCO form runs staged read diagnostics at a chosen clock. |
| `sdinfo` | DISCO | Identifies the embedded storage device. On the XMC4700 the card in the slot is `cat /dev/sd0`. |
| `sdram` | `--example shell` with `stm32h7-bench` | Brings up the external memory controller and tests the memory behind it with a pattern. |
| `sdread` | DISCO | Prints the first 64 bytes of a block, by block number. |
| `smp` | Pico-Pi | Reports the second application core: its hardware identity, its scheduler index and the interrupts each core has taken. `smp start` releases it by hand if it is not already running, and `smp spin` starts two unpinned busy threads and reports which cores the scheduler placed them on. |
| `spawn` | the platform crate | Loads a program from a file and runs it on the peer core. The file can be anywhere a volume is mounted, `/bin` included. |
| `speedtest` | a connectivity feature | Measures throughput in both directions against the helper script in the tools directory. |
| `spread` | XpressReal T3 | Starts four unpinned busy threads at once and reports the core each landed on, together with the kernel lock's contention counters. |
| `stacks` | any shell | Prints the deepest each thread's stack has ever been, against its size. A thread on the boot stack prints a dash, since the kernel did not allocate that stack and cannot measure it. A program in `/bin` where there is one, a builtin otherwise. |
| `suite` | `--example suite` | Runs the validation suite. With the argument `soak` it runs the sixty second soak instead. |
| `temp` | a bench board other than the XMC4700 | Prints the die temperature. The DISCO also prints the analogue supply voltage, and each board reads a different sensor. On the XMC4700 this is `cat /dev/temp0`. |
| `touch` | `--example shell` with `stm32h7-bench` | Prints touches from the touchscreen controller for ten seconds. |
| `uptime` | any shell | Prints the time since boot, in seconds and in ticks. It is a program in `/bin` on an image that has a root to keep it in, and a linked command on one that does not, which is the same arrangement `echo` has. |
| `wdg` | `--example shell` with `stm32h7-bench` | Sets the independent watchdog's timeout in seconds. The argument `bite` lets it expire, which resets the part, since the watchdog cannot be stopped once started. |
| `wifi` | Pico-Pi | Brings the wireless module up, scans for networks, and joins one with a name and a passphrase. What the radio is currently doing is `cat /dev/wlan0`. |

### One command that is not a command

The `thyra-cmd` crate registers `host-test-probe`, whose description is
that it exists only to be found. It is there so the host tests can check
that the registration mechanism works, and it appears in `help` only in
a host test build.
