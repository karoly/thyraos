# The built-in shell

The interactive console (the `thyra-shell` crate). It exists to make
every kernel and driver claim provable from a serial port: if a feature
cannot be demonstrated through a command, it is not considered done.

## Line editing

A cursor the arrow keys move: insert and delete happen at the cursor,
with left/right, Home/End (also Ctrl-A/Ctrl-E), Delete and backspace
all working mid-line; ESC clears the line. History (up/down) recalls
the last commands, and a recalled line is editable like any other.
Tab completion: command names complete natively; arguments complete
through a pluggable completer (`thyra_shell::set_completer`), which the
examples wire to the path tree so `cat /mnt/em<TAB>` works (a
mid-line Tab first jumps to the end, so what completes is what you
see). `exit` closes the session (the next byte reopens it); after
60 s of console silence the next keystroke first prints a greeting
banner with a system summary.

## Registering commands

Any crate adds commands with no registration list:

```rust
thyra_cmd::command!("mycmd", "one-line help", |args| {
    kprintln!("got: {args}");
});
```

The macro places an entry in the `.thyra_commands` linker section; the
shell walks the section. `help` lists everything present in the image.

Every command, and the condition under which it is present, is listed
in [reference.md](reference.md).

## Built-ins (the shell crate)

| command | does |
| --- | --- |
| `help` | list every command in this image |
| `ps` / `stacks` | thread table (every reachable core on AMP boards) / per-thread stack high-water marks (programs in `/bin` on an image with a root) |
| `uptime` | time since boot, in seconds and in ticks (a program in `/bin` on an image with a root, linked on one without) |
| `lscore` / `lsmem` | cores (with **measured** clock, peers probed live) / memory map |
| `kill [cN] <id>` | terminate a thread, on this core or a peer (ids from `ps`; idle and the caller are protected in the kernel). A program in `/bin` on an image with a root |
| `reboot` | reset via the platform hook (on an AMP secondary: restart just that core's image) |
| `heartbeat`, `echo` | tick liveness, argument echo (`echo` is a program in `/bin` wherever there is one to hold it) |

## The path tree (examples shell)

Devices and filesystems present as a tree: `ls`, `cat`, `cd`, `pwd`,
`fsum` (FNV-1a checksum), `mount`/`umount`, and the Unix file family
`cp`, `mv`, `rm`, `mkdir`, `rmdir`, `df` (FAT write support lives in
`thyra-fs`; `mv` renames in place on one volume and copies+deletes
across volumes). `mkfs <dev> yes [littlefs|fat16|fat32|exfat]` is a
pure formatter: littlefs on a flash device, else the FAT family sized to
the device; a fresh volume starts empty and is populated with `cp`.

- `ls` prints the long form everywhere, under a column header in
  inverse video: type and mode (`d` a
  directory, `b` block storage, `c` any other device, `-` a file),
  the owner (a device's holder, `-` when none), the size in bytes
  where one is known, the time the entry's fact began (a hold, a
  mount, as time since boot; `-` for the rest), then the name.
- `/dev`: the index of registered devices: the line ends with the
  tree node the driver bound and what the tree calls it (the node's
  `label`, a board's name for the part, else its `compatible`). A
  driver without a node shows its own short sentence instead. `cat /dev/<name>` prints the node,
  who holds the device, and its live state.
- `lsmem` lists the board's memory map and, under it, the live memory
  claims: the image's own RAM, the spans the tree set aside, and
  whatever a driver or thread has taken over (ADR 0005).
- `/sys`: the device model, the tree with each node's driver on it:
  one directory per node, one file per
  property; `cat` prints them. A node whose driver came up also
  carries the driver's files, one fact each and present only while
  the fact holds: `driver`, `state` (the live reading), `owner` (the
  holding thread's name, or the mount path of a mounted volume),
  `thread` (the holder's id, beside a thread owner), `blocks` and
  `erase-block` for storage. `owner` and `thread` show when the hold
  began, as time since boot (ADR 0004). LEDs and buttons are devices
  here too (`led0`, `button0`), generated from the tree.
- `/mnt/<vol>`: mounted volumes: FAT16, FAT32 or exFAT on a block
  device, littlefs on a flash device (the on-board NOR parts).
- `/` and everything under it: the root volume, on a board whose tree
  names one with `thyra,root`. Where a board has storage that is the
  storage; where it has none it is the romdisk, a read-only littlefs
  built into the image. `/bin` on it holds the board's programs.

Which commands are programs and which stay linked is settled by
[ADR 0008](adr/0008-what-stays-a-shell-builtin.md): what the shell needs
to be a shell (`cd`, `exit`, `help`), what serves `/dev` and `/sys`
(`ls`, `cat`), and what would need new scheduler surface to measure
(`lscore`) stay; everything else is a candidate. A command is taken out
of the shell only on an image that can hold the program.

**Programs are commands**: a word with no `/` in it is looked for in
`/bin`, and a TAP2 image found there is loaded, relocated and run with
the rest of the line as its arguments. A word containing a `/` is a
path and is run as given, so a program beside you runs as `./name`.
The working directory is deliberately not searched: a stale file at the
root of a volume would otherwise shadow the installed program of the
same name with nothing on screen to say so.

A program's exit status reaches the shell; nothing is printed when it
is zero. Trailing `&` backgrounds it; daemons (self-declared in the app
header) never hold the console; `kill` stops them.

**Getting programs onto a board**: `cargo xtask apps <board>` builds
every program under `apps/` and sends it to the board's `/bin` over the
console, acknowledging each chunk so the transfer runs at the speed the
flash manages. The board receives with `recv`, which reports the length
and an FNV-1a of what it wrote, the same number `fsum` prints. A board
with no storage carries its programs in its romdisk instead, and needs
nothing sent to it. `top` is such a program: a full-screen monitor showing every
core with cluster, load, and thread table. So is `led`, which lists the board's
lights and turns one on or off by number or by the name printed next to it.

## Multi-core commands (AMP boards)

| command | does |
| --- | --- |
| `connect` | interactive shell ON the peer core (`exit` or ctrl-d returns) |
| `core [start\|stop\|restart]` | peer-core lifecycle (DISCO: M4 via the boot gate; pico: M4 via the SRC) |
| `spawn /mnt/<vol>/<app>` | run a loadable app ON the peer (streamed to its loader) |
| `prime <n>` | ask the worker core to compute (round-trip demo) |

## Validation and measurement

| command | does |
| --- | --- |
| `suite` | run all 64 validation cases (see [testing.md](testing.md)); `suite soak` runs a 60 s soak |
| `memlat <hex-addr> <hex-len>` | dependent-read memory latency in cycles per access (writes to the region) |
| `ptest` | quick self-test of every kernel primitive |
| `app` | run the linked-in ABI-table proof app |

## Driver benches (per board)

Board-specific commands prove drivers on silicon: the DISCO's
(`temp`, `i2cscan`, `pwm`, `dac`, `date`, `wdg`, `resetcause`, `hsem`,
`sdinfo`, `sdread`, `flashid`, `dmatest`, `crc`, `mkfs`), the XMC's
(`temp`, `now`, `crc`, `sddiag`), and the LED/button commands shared
by every board that declares devices (`led`, `button`). What a device
*is doing* is not among them on the XMC: that is `cat /dev/<name>`,
per ADR 0003.
