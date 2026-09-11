# A real root, with reserved names over it

**Status:** accepted

## Context

The namespace has four roots and no floor. `/dev` is the device registry, `/sys`
the board tree, `/mnt` the mounted volumes, and at the time `/rom` the
image's built-in programs; `/` was a name for the set of them rather
than a place. `check_dir`
says so exactly: a closed match on those five strings, and `"no such path"` for
everything else.

That was right while storage was something a board mounted. It stops being right
the moment the system wants to live on storage: a configuration file, a program
that is not compiled in, a place to put a downloaded thing. Every one of those
wants a directory that is nobody's namespace root, and there is nowhere to put
one.

The mounted-volume shape has the same edge. A volume is reachable at
`/mnt/<name>` where the name is the storage device's registry name, and
`Mounts::split` derives the volume by stripping that fixed prefix. One
chokepoint, which is fortunate, but it means "which volume is this path on" and
"what is this path called" are the same question, and a volume at `/` has no
answer to the second.

## Decision

A board may mount a filesystem at `/`. The four namespace roots become reserved
names layered over it.

**Reserved, not merged.** `/dev`, `/sys` and `/mnt` keep their meanings
and win every lookup. Creating any of them on the root volume is refused, in
`Mounts::with`, so the one check covers both the shell's `mkdir` and the
filesystem ABI's. Nothing can be shadowed, so `ls /` never has to reconcile a
collision: it prints the reserved names first, with `-` where a directory
that is not a file has no size and no time, and the volume's own entries below.

**Root has a name in the mount table.** The reserved name `"root"`, mapping to
`/`. `Entry` keeps its twelve bytes, `split` keeps its "return a volume name"
contract that the copy and move commands depend on for their same-volume check,
and `df` and `mount` have something to print.

**Root is a capability.** A board declares its root device with `thyra,root` in
its tree, matched against the device's node path. A board that declares none
keeps exactly the namespace it has today. `thyra,export` cannot carry this: it
is one string per node, the storage nodes already spend it, and it generates a
register base rather than a device name.

**The application ABI reaches the root volume, and no further.** It gets `/bin`,
`/etc` and anything else on the volume. It does not get `/dev` or `/sys`, which
stay behind the linked commands, where the driver status callbacks already live.

**Mounting is what guards the device.** A command that would write the storage
under a mounted volume asks the mount table and refuses. Not the device
ownership registry: that binds a holder to the calling thread and releases it
when the thread exits, which is right for an LED a task took and wrong for a
mount that outlives the boot task that made it.

## Consequences

The device registry keeps reporting a mount as a mount. Had the guard been a
device claim, `ls /dev` and `cat /dev/flash0` would have started saying "held by
shell (thread 3)" in place of "mounted at /", which is the less useful of the
two facts.

Formatting gets narrower and safer. `mkfs` unmounts everything today, on the
reasoning that a stale mount would read the old world. Under a root that is
collateral damage on an unrelated device, so it becomes a per-device refusal.

The glossary changes with the code. The Namespace entry listed exactly four
roots and put "filesystem root" under *Avoid*; the Volume entry defined a volume
as reachable under `/mnt/<name>`. Both are rewritten in the same commit as this
document, because a glossary that describes the previous design is worse than no
glossary.

ADR 0002 described the filesystem ABI as absolute `/mnt/<vol>/...` paths. That
is amended rather than replaced: the ABI's paths are still absolute, and the set
of them it will resolve now includes the root volume.

Two mount slots become three, and the slot count becomes per image rather than
per board. A littlefs slot costs about 5 KiB of static RAM whatever the volume's
size, and on a dual-core part the second image will never mount anything and
should not pay for the possibility.

### On "one implementation, in one place"

Phase 2 of the plan deletes a shell builtin as its program lands. That phrase is
scoped to `os/shell`, the shell every board runs, and this ADR is where that
scope is written down rather than left to be discovered.

`apps/shell` keeps its own `echo` and `uptime`. It is a demonstration that the
ABI is sufficient to write a shell, it has no command fallback at all, and the
ABI has no call that loads and runs a program, so it could not reach `/bin` if
it wanted to. Giving it one is the interesting idea and a larger one: an exec
call is what would let the shell itself become disk-loaded, which ADR 0001 lists
as its own step and which this work deliberately leaves alone.

### Closing ADR 0001's fork

ADR 0001 left open whether a command becomes a loadable program the shell execs
or an app-registered callback over the ABI, calling the first "the clean end
state" and deferring the choice until the filesystem and exec ABI existed. They
exist. The choice is the program.

The registration branch was not obviously worse and deserves its epitaph: it
would have solved argument passing, `help` and tab completion in one move, since
a registered command arrives with its argument string and is enumerable by
definition. What it does not buy is the thing the program model exists for,
which is a command that can be replaced without rebuilding the kernel that runs
it. That is the whole point, so the program wins, and `help` and completion pay
for it by learning to look at `/bin`.

## Amended, the same day

Three of the decisions above were overtaken within hours of being
written, each by a question from the bench that was better than the
answer recorded here. They are amended rather than rewritten, because
what was decided and why it changed is worth more than a document that
looks as though it was right the first time.

**`/rom` is gone, and the reserved names are three.** It was a flat
table of built-in files bolted beside the filesystem, with its own
listing, its own `cat`, its own `cp` special case and its own entry on
the search path. Everything it did a volume does, and a namespace root
that can never contain anything is a trap rather than a feature.

**Programs are not carried in the image, except where a board has
nowhere else to keep them.** The plan had the image embed its programs
and a board command copy them onto its own volume, which is the same
bytes twice on one board. A board with storage is now given its
programs from the host, over the console; a board with none declares
`thyra,romdisk` and carries a read-only volume of them, which is a
volume like any other rather than a second mechanism.

**The builtins that move are not gated per image.** The reasoning here
was that an image with no root has no `/bin` for a command to live in,
so the deletion had to be conditional. Once every board has a root,
whether on storage or in a romdisk, that condition is always true and
the gate is dead weight.

> **Wrong, and corrected on 11 September.** "Every board has a root" was
> a plan, not a fact. Only one storage-less board declares a romdisk,
> and QEMU riscv64 does not link the filesystem at all, so it has no
> `/bin` to hold anything and no way to be given one. `echo` had been
> deleted outright by then, which took it off that board for good: typing
> it answered "unknown command". The gate the original text called dead
> weight is back as the `programs` feature on `thyra-shell`, turned on by
> `thyra-platform/root-mount`, and it is the condition the plan named in
> the first place. An image with a root gets `echo` and `uptime` from
> `/bin`; an image without keeps them linked. The lesson is narrow and
> worth keeping: a capability every board is *going to* have is not one
> every board has, and deleting the fallback is what makes the
> difference visible.

What survives unchanged is the shape: reserved names over a real root,
enforcement where paths are resolved rather than in each command, the
application ABI reaching the root volume and no further, and a mount
guarding its own device.
