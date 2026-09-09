# One tree: a driver's files under its node

**Status:** accepted

## Context

A board presented its hardware twice. `/dt` (now `/sys`) was the device tree, one
directory per node with a file per property: what the hardware is,
whether or not anything drives it. `/dev` was the registry: what came
up, with a class, a sentence and a live status. Neither knew about
the other. `cat /dt/leds/led-0` gave the pin and the polarity of the
red LED, and `ls /dev` did not list an LED at all, because LEDs and
buttons lived in a generated ownership layer the registry never heard
of. A device's wiring and its state sat in two places with no link,
and ownership was a bit in a static mask that said "taken" and
nothing else: not who, not since when, and not released when the
taker died.

Linux keeps the same two views apart and joins them through a third,
the device model under `/sys`, where a platform device carries an
`of_node` symlink into `/proc/device-tree`. We have no third view and
no wish for one.

## Decision

Every device is a tree node, and a node whose driver came up grows
the driver's files beside the tree's properties. One file, one fact,
and a file exists only while its fact does:

- `driver`: the registry name of the driver that bound the node.
- `state`: the live reading, the driver's status hook.
- `owner`: who holds the device. For a pin it is the holding thread's
  name (a loaded app runs as a thread of its own name); for a block
  device it is the mount path. No holder, no file.
- `thread`: the holding thread's id, only beside an `owner` that is a
  thread. A mount grows no thread file.
- `blocks` and `erase-block`: a block device's capacity and a flash
  device's erase geometry.

A file with a beginning carries its stamp: `owner` and `thread` show
the tick the claim or the mount happened, as time since boot until a
calendar-backed clock exists.

The registry entry names its node (`node: Some("/leds/led-0")`), and
the tree compiler emits the node's path for every exported device so
an image writes `board::QSPI_PATH` rather than a string. Chip blocks
that had drivers but no nodes (timers, watchdogs, calendars, CRC, DMA,
ADC) get nodes in the chip fragment: the fragment says what the
silicon has, so it should have said so already.

Ownership moves into the kernel. `dev::claim` records the calling
thread and the tick against the device and refuses a second taker;
the handle releases on drop; the scheduler releases everything a
thread held when it exits or is killed. LEDs and buttons become
registry entries generated from the tree (`led0`, `button0`, with the
silkscreen label in the sentence), so `ls /dev` lists what
`ls /sys/leds` promises, and `take_led` is a claim on that entry.

`/dev` stays as the index of short names: `mount /dev/flash0` keeps
working, `ls /dev` shows each device's node, and `cat /dev/<name>`
prints the node, the holder and the state.

The tree is `/sys`, renamed from `/dt`: with the drivers' files on
its nodes it is the device model rather than a dump of the blob, and
that is the name people know for it. The `dt` verb stays as the raw
blob dump.

Operations stay verbs. The tree has no write path, and inventing one
for `led` would be a second mechanism beside the commands every other
device uses.

## Consequences

- `ls /sys/<node>` on a bound node lists the driver's files after the
  properties; `cat` reads any one of them, or the node as a whole.
- A device that can be held shows who holds it, and a thread that
  dies takes nothing with it.
- A chip fragment is expected to declare the blocks its image
  drives. A driver without a node still registers, listed with `-`
  in `ls /dev`, and is the sign that the fragment is missing a node.
- Timestamps are ticks since boot. A kernel wall clock is the
  follow-up, at which point the same files show civil time.
