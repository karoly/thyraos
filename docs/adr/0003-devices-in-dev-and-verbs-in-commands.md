# Devices in /dev, verbs in commands

**Status:** accepted

## Context

The shell grew a command per peripheral. On the Pico-Pi alone, `phy`,
`caam` and `pmic` all meant "print the state of one device", in three
different spellings, with three different output shapes, and none of
them was discoverable from `ls /dev`: the eMMC was the only device the
board registered, so the radio and the random generator existed only as
commands. Asking "what does this board have?" gave a different answer
depending on whether you asked `ls /dev`, `ls /dt` or `help`.

The board file had the same problem in the large. `bsp/pico-pi-imx7/a7/src/main.rs`
was 1250 lines and held the console, the translation tables, the PMIC,
the core clock, the Ethernet controller, the WiFi module, the crypto
engine, the eMMC, the messaging unit and both secondary cores. Every
other board in the tree had already split into modules.

Two shapes of question keep being confused:

- **What is this thing, and what is it doing right now?** A reading.
  Repeatable, side-effect-free, and interesting for every device.
- **Do this.** An action: join a network, mount a volume, change a
  clock, start a core.

Only the second needs a verb.

## Decision

- **`/dev` is the noun namespace, and `cat /dev/<name>` is how a device
  is read.** Every device a board brings up registers, whether or not
  it stores bytes: the radio, the random generator and the power
  management chip are devices in exactly the sense that matters here,
  which is that they exist, they came up, and they have state worth
  reading. `/dt` stays "what the tree describes"; `/dev` stays "what
  actually came up".

- **`Device` gains a `status` hook.** `info` says what a device *is*
  and never changes. `status` is an optional `fn()` that prints what it
  is *doing*, and `cat /dev/<name>` prints the second under the first.
  A link's speed, a generator's output and a rail's voltage all belong
  there. `None` for a device whose `info` is the whole story.

- **A command is a verb.** `wifi join`, `net`, `mount`, `mkfs`,
  `cpufreq 792`, `core start`, `smp start` all *do* something and stay.
  Commands that only reported are retired into status hooks: `phy`
  became `cat /dev/eth0`, `caam` became `cat /dev/rng0`, `pmic` became
  `cat /dev/pmic0`, and `wifi status` became `cat /dev/wlan0`.

- **A bring-up experiment is not a reading.** `smp spin` and `mu ring`
  stay commands: they run a measurement, they are not idempotent, and
  their answer is about the machine rather than about one device.

- **The hook lives with whoever owns the knowledge, the entry lives
  with the board.** The `Device` statics are all in the board's
  `devices.rs`, so one file answers "what does this board publish?".
  The hook can point anywhere: the two links' hooks point into the
  platform, which owns them and which `net` runs on, so the board file
  no longer carries a second copy of the clock gates and the management
  bus divider.

- **A board file is the board.** `main.rs` keeps boot, console,
  translation tables, the vector table and `platform_tasks`; everything
  else goes to a module named after the hardware. The Pico-Pi's went
  from 1250 lines to 241, alongside `devices.rs`, `net.rs`, `power.rs`,
  `m4.rs` and `smp.rs`.

## Consequences

- The command surface shrinks and stops being board-shaped. `cat` works
  the same on every device on every board, which is worth more than
  each command's bespoke output was.
- A status hook runs with whatever locks its device needs, from the
  shell's thread. It must be a reading: cheap, safe to repeat, and safe
  while something else is using the device. `cat /dev/eth0` reads the
  management bus without resetting the controller; the old `phy`
  command opened the clock gates if it found them shut, which is a
  repair and does not belong in a reading.
- `cat /dev/rng0` consumes entropy, because proving a generator
  produces means drawing from it. That is the intended cost.
- Boards register more devices than before, and the registry table is
  fixed at 8 slots. A board that outgrows it gets a `devreg:` line per
  device it could not register, not a panic.
- The device tree still does not describe the radio or the crypto
  engine as `/dt` nodes on this board; `/dev` now shows both. Closing
  that gap is a separate change to the board tree.
- The rule is applied to the Pico-Pi here, because that is the board
  with the sprawl and the board on the bench. The bench `eth` command
  in `thyra-examples` is the same reporting shape and should become
  `cat /dev/eth0` on the DISCO and the XMC4700 too, once those boards
  register their links and there is hardware in front of us to check
  it on.
