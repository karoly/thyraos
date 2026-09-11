# Plan: root filesystem, /bin, on-chip flash, and a bootloader

Four phases that turn storage from a thing a board mounts into the thing the
system lives on. Settled through five rounds of adversarial review; every fact
below was read from the tree and carries its citation, in the spirit of
[writing-style.md](writing-style.md).

The phases are independently useful, so one that stalls leaves the tree working.

**Status, 11 September 2026.** Phase 1 is built and running on the FRDM-MCXN947.
Phase 2 is built as far as the fifth step: arguments and an exit status
(`API_VERSION` 7), a search path, host-driven provisioning, `help` and
completion over `/bin`, and `echo`, `led` and `uptime` as programs.
Version 8 then added `thread_core` and `thread_kill`, which took `ps`,
`stacks` and `kill` out of the shell too. Phases 3 and 4 are
untouched.

Two decisions were overtaken while it was being built, and are marked where they
appear rather than quietly rewritten: `/rom` was deleted instead of kept as a
reserved name, and `install` on the board gave way to a push from the host.
Where the text below and the tree disagree, the tree is right; the section
headed "the builtins are deleted, per image" is the one that aged worst.

## The governing principle

**The kernel's primary storage is always the on-chip flash. No board is assumed
to have an external one.**

A board's own flash is the one storage every part that has any storage has; an
external chip is a board's decision and the boards make it differently. So the
kernel, the loader and any recovery copy live on-chip, and external storage
carries files: a root filesystem, `/bin`, data. A design that puts the kernel on
a QSPI part works on the MCXN and the XMC and nowhere else.

Scope of "always": five boards have on-chip flash to be primary
(FRDM-MCXN947, LPCXpresso55S69, Thingy:53, STM32H745I-DISCO, XMC4700 Relax).
The other six declare no flash region at all and are placed in RAM by a prior
loader: the Pico-Pi, the T3, the Duo S, the maix, and both QEMU targets. Phases
3 and 4 do not reach them.

---

## Phase 1: a real root

### Where it lives

The QSPI, on boards that have one. Three reasons, all sourced:

1. The leftover internal flash is two separate holes, not one span
   (`bsp/frdm-mcxn947/link-core0.ld:11`, `link-core1.ld:10`).
2. Internal flash is not writable yet: that is phase 3.
3. **An on-chip write stalls the machine.** While the controller works "the
   array is unreadable and a core fetching from it stalls, so interrupts are off
   for the duration and core 1 simply waits"
   (`os/drivers/src/lpc55/flashctl.rs:21-25`, UM11126 5.7.10). The whole array,
   so read-while-write across blocks does not rescue it. A root filesystem on
   the flash the core executes from would stall the system on every write.

The QSPI keeps the whole chip. Nothing needs raw sectors there, so `mkfs` needs
no extent argument and the device geometry is untouched.

Boards with no external storage keep today's synthetic root. Root is a
capability, not a requirement.

### The shape of `/`

An overlay. `/dev`, `/sys`, `/mnt` and `/rom` are reserved names layered over
the root volume; `mkdir /dev` is refused, so shadowing cannot happen. `ls /`
prints the four reserved names first, with `-` in the size and time columns,
then the volume's own entries.

**Overtaken: there are three.** `/rom` was a read-only place for programs that
existed because nothing could write to the root. Once the root was real and a
host could push into `/bin`, it was a second copy of the same files with a
different path, so it was deleted rather than reserved. A board with no storage
carries a romdisk mounted as the root instead, which puts its programs in `/bin`
like everyone else's.

Root takes the reserved table name `"root"`, mapping to `/`. That keeps
`Entry`'s 12-byte name (`os/platform/src/mounts.rs:190`) and keeps `split`'s
"return a name" contract, which `do_cp` and `mv` depend on for their
same-volume check (`os/platform/src/lib.rs:1236-1240`, `:1341-1346`).

### Steps, in commit order

1. **ADR 0007 and the `CONTEXT.md` rewrites.** The Namespace entry lists exactly
   four roots and puts "filesystem root" under *Avoid*; the Volume entry defines
   a volume as reachable under `/mnt/<name>`. Both are invalidated here, and
   ADR 0002's `/mnt`-shaped ABI needs amending. This commit also records the
   overlay model, the reserved names, the ABI-reach decision, and that "one
   implementation, in one place" is scoped to `os/shell`.
2. **The root device is guarded by its mount.** `qspitest` and `mkfs` ask
   `mounts().mount_of(dev)` (`mounts.rs:301-304`) and refuse when it answers.
   Not `dev::claim`: that binds to `sched::current()` and the scheduler releases
   it on thread exit (`os/kernel/src/dev.rs:262-268`, `:294-295`, `:322-331`),
   so an auto-mount from a boot task that exits, the shape `chan_init` already
   uses (`os/platform/src/amp.rs:31-33`), would drop the guard while the mount
   lived on. `mount_of` also leaves `holder_name` (`lib.rs:224-231`) and
   `cat /dev/x` (`:1565`) saying "mounted at ...", which a claim would have
   replaced with the less useful "held by shell (thread 3)".
   This step also replaces `mkfs`'s blanket `unmount_all` (`lib.rs:1055`) with a
   per-device refusal: the two are contradictory as they stand, and under root
   the blanket unmount would drop root as collateral when formatting an
   unrelated device. Testable immediately, since `mount` already exists.
3. **Mount at a path, and `split` with it.** One commit: `split` derives the
   volume by stripping a fixed `/mnt/` prefix (`mounts.rs:320-326`), so a target
   path nothing reads is not a working intermediate state. Unify `PATH_MAX` 96
   (`lib.rs:717`) and `PMAX` 128 (`fsabi.rs:31`) here too. `Mounts::mount` has
   four call sites and two are invisible to the default build: `mount_one`
   (`lib.rs:978`), `apps/shell/src/lib.rs:55` (only under the `appshell`
   feature) and `os/platform/src/tests.rs:186`, `:196` (host tests). Not done
   until `--example appshell` builds and `cargo test -p thyra-platform` passes.
4. **Reserved names enforced in `Mounts::with`**, so one check covers the
   shell's `mkdir` (`lib.rs:1418`) and `fsabi::mkdir` (`fsabi.rs:380`).
   Enforcement before rendering: otherwise there is a commit in which a user can
   create `/dev` on the volume that `ls /` will never show.
5. **The sites `split` does not carry.** Routing funnels through `split`;
   enumeration does not. Three closed matches hand-enumerate the four roots and
   each needs its own arm, including the `ls /` rendering above: `check_dir`
   (`lib.rs:775-800`), `ls` (`:1445-1538`), `complete_path` (`:886-936`). Then
   the message and help-text sites: `with_two` (`mounts.rs:341-360`), `do_cp`
   (`lib.rs:1204`, `:1236`), `mv` (`:1341-1345`), `df`'s hardcoded `/mnt/{}`
   (`:1152`), `fsum` (`:1611-1613`), `holder_name` (`:230`), `cat /dev/x`
   (`:1565`), `exec_fallback`'s `/mnt/` gate (`:594`), `mount` and `umount`
   (`:945`, `:1000`, `:1012-1017`), and `mkfs`'s instruction (`:1063`).
6. **`SLOTS` per image**, behind a `root-mount` feature on `thyra-platform`.
   Per image, not per board: both MCXN images sit on the same board, and it is
   core 1, with 35.6 KiB of headroom and nothing it will ever mount, that must
   not pay the 5,120 bytes a slot costs (a 1,024-byte bitmap sized by
   `MAX_BLOCKS = 8192` plus a 4,096-byte cache, `os/fs/lfs/src/lib.rs:48`,
   `:116`). The tree already does this: core 0 takes `thyra-platform` with
   `eth-mcxn` and core 1 with `peer-kernel`
   (`soc/mcxn947/core0/Cargo.toml:21`, `core1/Cargo.toml:16`), built as separate
   packages with no feature unification. `SLOTS` is three hand-written pairs
   (`mounts.rs:212`, `:217`, `:298`), `unmount_all` is one of them, and
   `os/platform/src/tests.rs:198-200` asserts `TableFull` with the comment "two
   slots, both taken", so that host test moves with it.
7. **`thyra,root` in the tree**, matched against `dev.node`, which `Device`
   already carries (`bsp/frdm-mcxn947/devices.rs:221`) and which
   `tools/dtc/src/codegen.rs:275` already emits as `<NAME>_PATH`. Its own
   commit: the property is absent from nine board trees, so codegen has to emit
   the const conditionally or every other board stops building. The
   `thyra,export` handling is already `Option`-shaped (`codegen.rs:230-231`),
   so the pattern is there.
   Note `thyra,export` cannot carry this: one string per node, and the QSPI node
   already spends it on `"QSPI"` (`bsp/frdm-mcxn947/board.dts:47`).
8. **Auto-mount at boot**, reporting failure without blocking the prompt.

### Verification

`ls /` lists the reserved names over real directories. `mkdir /etc`, a file in
it, `reboot`, the file still there. `mkdir /dev` refused. `qspitest` refused
while root is mounted. `df` names root. A board with no root device behaves
exactly as today.

Measure the boot-time cost of the mount: `Volume::mount` always calls
`rebuild_used`, a full tree walk, and it now sits in front of the first prompt.
Nobody has timed it on this part.

---

## Phase 2: /bin

### What it is for

Proving the app model end to end, per ADR 0001. **Not image size**: the whole
command registry is 960 bytes of `.thyra_commands` against 215,580 bytes of
`.text` in the MCXN core 0 release image.

ADR 0001 left an explicit fork between loadable programs and ABI-registered
callbacks, calling the `/bin` model "the clean end state". ADR 0007 closes it in
writing rather than by drift.

### What moves, and what cannot

**`echo`, `led`, and `uptime`.** That is the whole set.

The ABI reaches the root volume only. Every hook in `os/platform/src/fsabi.rs`
routes through `Mounts::with`, which returns `"not under /mnt"` for anything
else (`mounts.rs:319-336`), and that stays true for `/dev` and `/sys`. So:

- **`ls` and `cat` cannot move.** They serve all four namespace roots today, and
  `cat /dev/x` runs driver status callbacks.
- **`help` cannot move.** The registry is a linker section no app can see
  (`os/cmd/src/lib.rs:16-57`).
- **`lscore` cannot move.** It needs a measured clock pinned to a core and the
  `PEER_PROBE` hook; `AbiCoreInfo` carries nominal MHz only
  (`os/api/src/lib.rs:219-230`). Its own comments say why that matters: a stale
  constant should show up rather than be repeated back, and a peer's state is
  reported from evidence rather than from the table
  (`os/shell/src/lib.rs:222-225`, `:253-256`). Giving the ABI a measured figure
  means giving it a thread-pinning primitive, which is a scheduler change.
- **`ps` would move only degraded.** On this board it is always the every-core
  view (`amp.rs:48` is unconditional) and `AbiThreadInfo` has no core field
  (`os/api/src/lib.rs:324-336`), so the first column, the one that matters on a
  dual-core part, would be lost.

  **It moved, undegraded, in ABI version 8.** The core field is not on
  `AbiThreadInfo`, which is written into a buffer the app sized and so cannot
  grow without overrunning an older app; it is a call of its own,
  `thread_core`. The every-core view needed no hook either: a cluster is the
  set of cores one kernel schedules, so a program reads the core table, prints
  its own kernel's threads once, and asks the rest over the transport.
- **`reboot` proves nothing**: it never returns.
- **`fsum` was in the set and is out.** Registry-first dispatch returns on the
  first match (`os/shell/src/lib.rs:461-468`), so a linked `fsum` shadows
  `/bin/fsum` for any bare word, forever. It is also the tree's
  copy-verification tool across three boards and five documents, which makes it
  the worst candidate for a divergent second copy.

**`led` replaced the planned `/bin/fail`.** `fail` was to exist only because
nothing else in the set could fail, and a non-zero exit had to be proved
somewhere. Both halves of that reasoning expired: the exit path was proved on
the board during the ABI work, by `top` returning 7, and `led` fails on its own
whenever it is given a light the board does not have. `led` also closes a real
gap rather than standing in for one. Every image registers its LEDs as devices,
but the command that drove them lives in a bench crate that a default image does
not build, so a default image could list `led0` and offer no way to turn it on.
As a program it reads the registry instead of a board constant, so it works on
any board without being told which.

Reversing dispatch so `/bin` shadows the registry was rejected: a file on a
mounted volume silently replacing `mkfs` or `reboot` is a problem nothing here
needs.

### Arguments and exit status

Neither exists today. `exec_fallback` returns false for any word containing a
space, "apps take no arguments yet" (`lib.rs:577`), and `AppEntry` is
`extern "C" fn(*const ThyraApi)` (`os/api/src/lib.rs:358`).

An `api.args()` pull plus an exit code, `API_VERSION` 6 to 7. The TAP2 header
stays 36 bytes and relocations stay last, so the streaming property survives.

### The builtins are deleted, per image

Behind the same `root-mount` feature. On an image with a root the command lives
in `/bin`; on an image without, it stays linked. That is one implementation in
one place in the only sense in which it can be true, since an image with no root
has no `/bin` for a command to live in.

Deleting globally does not survive contact, and it did not: `echo` was
deleted outright anyway, which took it off QEMU riscv64, a board with no
filesystem to hold a program and no way to be given one. The gate is back as
`thyra-shell`'s `programs` feature. The original reasoning, which was right:
`command!("echo")` and
`command!("uptime")` are in `os/shell/src/lib.rs:38`, `:40`, linked into every
image, and `uptime` is a written acceptance criterion on a board that could
never get them back (`bsp/lpcxpresso55s69/ROADMAP.md:94`, `README.md:53`,
`:58`, plus the MCXN's own and a code comment at
`soc/mcxn947/core0/src/main.rs:90`).

Consequences, accepted:

- **`help` and completion learn `/bin`.** `os/shell/src/lib.rs:17-18` ("`help`
  is the authority for a given build, since a command exists exactly when its
  crate is linked") becomes false on an image with a root. `help` grows a
  `/bin` section with a failure path that says "root not mounted" rather than
  silently listing less; first-word completion extends the `word_start == 0`
  branch of `candidates` (`:524-544`), which runs on every Tab, so it becomes a
  `/bin` read per keystroke.
- **`apps/shell` keeps its own copies** (`apps/shell/src/lib.rs:115-118`,
  `:126-130`). It has no command fallback at all (`:132-136`) and the ABI has no
  call that runs a program, so it could not reach `/bin` if it wanted to. ADR
  0007 says out loud that "one place" is scoped to `os/shell`.
- **Documentation moves with the code**, saying "linked, or in `/bin` on boards
  with a root": `docs/shell.md:43`, `:47`, `docs/reference.md:205`, `:247`,
  `docs/api.md:81`, `os/shell/src/lib.rs:16`,
  `projects/examples/thyraos/src/lib.rs:16`, and the runtime command list at
  `projects/examples/boards/pico/src/lib.rs:48`.

Nothing in the harness types these words, so the cost is documentation and one
board procedure, not test breakage.

### Provisioning

`/rom` plus an `install` command. The machinery exists: `ROM_FILES`
(`lib.rs:558`), a recursive `/rom` copy already special-cased for exactly this
(`lib.rs:1209-1218`), and `mkfs` already printing the instruction (`:1063`).
Since size was never the goal, keeping the binaries in the image costs nothing
this plan wanted.

`install` runs by hand, once per board, documented next to the `mkfs` line
already in the MCXN README. Not a first-boot populate: a board that writes to
its own filesystem during boot is a new failure mode on the one path that has to
be reliable.

### Steps

1. `api.args()` and an exit code, `API_VERSION` to 7. Gates everything else.
2. A search path in `exec_fallback`, `/bin` after the working directory.
3. `install`, so a board can be populated before anything is taken away.
4. `help` and completion learn `/bin`, before the first builtin goes.
5. `echo` end to end, its builtin compiled out on root images, and `echo` added
   to `ROM_FILES` in the same commit. Not `uptime` first: it takes no arguments
   and would hide the problem step 1 exists to solve.
6. xtask builds many. `build_tapp(p, release, package, stem)` is already
   generic; the per-app `THYRA_TAPP` env vars and their `include_bytes!`
   (`lib.rs:552-553`) are not.
7. `led`, then `uptime`.

### The arena, and why `/bin` commands do not compose

`top` reserves 14,484 bytes of the 32,768-byte arena (blob 6,032 + bss 4,100 +
stack 4,096, plus 256 bytes of slack so the stack base can be 256-aligned for
the MPU guard, `os/kernel/src/loader.rs:302`), and every app built by
`apps/tapp.ld` asks for a 4,096-byte stack. Allocation is first-fit with no
compaction (`:142-173`), so an exited app can leave an unusable hole.
`MAX_APPS = 4` is never the binding limit; the arena is.

So `/bin` commands run one at a time and do not compose. When something actually
wants two live programs, shrink the default TAP2 stack before growing the 32 KiB
arena: 4,096 bytes for an `echo` is the more obvious waste.

---

## Phase 3: the on-chip flash write path

A prerequisite for anything that boots, and one driver per chip family.

**One family already has it.** `os/drivers/src/lpc55/flashctl.rs` drives the
LPC55S69's controller directly, with erase and program proven on the board. It is
not wired to a device: `os/drivers/src/lpc55/mod.rs:22` is its only reference in
the tree, so making it a `/dev` entry with a `Flash` view is the first piece of
work.

Its header settles the pattern before the second implementation starts:

- **Never the ROM API.** NXP's ROM flash driver "keeps its stack in the bottom of
  SRAM0 and its data in SRAMX, which are the kernel's and the cross-core area's,
  and a call to it took core 0 down even with interrupts off and core 1 held"
  (`flashctl.rs:4-8`). The MCXN's notes reach the same conclusion independently
  (`bsp/frdm-mcxn947/ROADMAP.md:444-458`).
- **Track erasure, never read it.** "Telling an erased page from a programmed one
  is not [proven]" (`flashctl.rs:23-24`), and on the MCXN an erased page reads
  back as an ECC error rather than 0xFF. So erasure is state a driver records,
  not state it queries, and a bootloader needs somewhere persistent to record it.
- **A word cannot be reprogrammed without an erase** (`flashctl.rs:17-19`, UM11126
  5.7.13), so the driver only programs whole pages into erased pages. A boot
  selector that flips between A and B therefore cannot be a rewritten word: it
  needs a page erase per flip, or a log of stamps within a page.
- **A write stalls the machine** (`flashctl.rs:21-25`). Budget it as a deliberate
  outage, not a background task.

---

## Phase 4: the bootloader

**The MCXN, the XMC4700 and the Thingy:53.** Stated as a limitation, not a
scope: a loader designed against one part is honest, one designed against an
imagined set is how a thin handover contract erodes.

A separate image at the reset vector that brings up the minimum, picks between
two on-chip kernel slots by checksum and a selector, and jumps. It promises
nothing beyond "your bytes are at this address"; the kernel re-initialises clocks
and console itself, as it does today.

### A/B slots, both on-chip

The slot being written is never the slot being booted, so an interrupted update
cannot produce an unbootable board. This matters more than a corrupt config,
because the likeliest failure is a torn update, and it is why the kernel does not
live on the littlefs: rename there is create-then-delete with no orphan
bookkeeping (`os/fs/lfs/src/lib.rs:24-31`), so write-new-then-rename-over has a
window where both names or neither exist. Leaving the filesystem also means the
loader needs no `thyra-lfs` at all.

**A/B doubles the kernel's on-chip footprint, and that does not fit everywhere.**
Spans from the linker scripts, images from the built binaries:

| Board | Core 0 span | Image | Loader + A + B |
|---|---|---|---|
| FRDM-MCXN947 | 1024 KiB | 259 KiB release, 696 KiB debug | fits in release, not in debug |
| Thingy:53 app | 1024 KiB | 144 KiB | comfortable |
| XMC4700 Relax | 2048 KiB | 635 KiB debug | fits even unoptimised |
| STM32H745I-DISCO | 1024 KiB per core | 740 KiB | does not fit at this build |
| LPCXpresso55S69 | 288 KiB | 139 KiB, or 250 KiB for the shell example | **no room, see below** |

### The update flow

Staged through a file, because an on-chip write stalls the array
(`flashctl.rs:21-25`): the console ISR is off while programming, and core 0's
180,224-byte RAM span cannot hold a 264,712-byte image. So: receive into a file
on the root filesystem at whatever rate the console gives, checksum it, then take
one long deliberate stall to program it into the inactive slot.

**A board gets a loader only if it has somewhere to stage.** Phase 4 therefore
depends on phase 1, which was not obvious until the stall was accounted for.

### The boards that get no loader

The LPCXpresso55S69 is fully allocated: 288 KiB core 0, a 32 KiB run-time store
at 0x48000 that its linker script already reserves
(`bsp/lpcxpresso55s69/link-core0.ld:1`), and 310 KiB core 1 at 0x00050000, which
is 630 KiB of a 640 KiB part. There is nowhere to put a loader, and two slots of
even the smallest image are 278 KiB in a 288 KiB span.

So: **no loader on the LPC, ROM ISP as its recovery story**, written as a
first-class per-board answer rather than left as a gap.

### The second core

No A/B for it. Core 0's kernel is what bricks a board; a bad core 1 image gives a
core that does not answer, which `lscore` already reports from evidence and which
the version check will name. Degraded, not dead. Core 1 keeps booting from its
fixed address, released by core 0 through `CPBOOT` as today.

Skew between the two is caught by extending what exists rather than inventing it:
`CTL_VERSION` (`os/platform/src/comm.rs:63`) is already carried in every
`CtlRequest` and already refused on mismatch (`amp.rs:448`); what is missing is
coverage of the other channels. Publish it from `peer::shared_init`
(`soc/mcxn947/core0/src/main.rs:64`), before core 1 is released, so a peer that
reads a version it does not speak stops before touching a ring it may lay out
differently. Not `chan_init`: that runs after core 1 is already executing, and
its job is to reset the channels it would be reading.

### What xtask flashes

Three regions on the MCXN: the loader at 0x00000000, slot A inside core 0's
block, core 1 at 0x00100000. `install` writes the loader and slot A; `run` writes
only slot A and resets. The loader is the one artifact that must not be corrupted
by a routine build-and-run, and splitting the two matches what those commands
already mean in xtask.

### Verification

A kernel loaded from slot A boots. A corrupted slot A falls back to slot B. An
update interrupted mid-write leaves a bootable board. A version-skewed core 1
prints a refusal rather than misbehaving.

And first, before the first loader is ever flashed: **recover the board from ISP
mode on purpose**. A recovery path first exercised during an incident is not a
recovery path.

---

## Testing

The suite touches no filesystem today, because it runs on boards with no
storage. The filesystem case is compiled in under the `root-mount` feature, so
absent boards never see it. That needs no skip verdict, no change to the suite
transcript the harness reads, and it keeps the count honest per image.

---

## Out of scope, deliberately

Execute in place from external flash; moving driver-facing commands to programs;
the shell itself becoming a disk-loaded app; an ABI exec call (which is what
would let `apps/shell` reach `/bin`, and which is ADR 0001 step 4); the pico's
U-Boot chain.

**A root on a board's own flash** is an open question rather than an exclusion.
Once phase 3 exists it becomes possible, but a 32 KiB store that cannot hold
`/bin` is a root in name only, and a littlefs volume there costs 5,120 bytes of
RAM whatever its size. Wire the store to `/dev` in phase 3, mount it under
`/mnt`, and leave `/` synthetic on those boards until one has a reason.
