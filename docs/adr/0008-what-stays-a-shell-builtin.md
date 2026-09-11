# What stays a shell builtin

**Status:** accepted

## Context

Eight commands are programs now, and each one raised the same argument again
from the start: should this be a program? ADR 0001 called `/bin` "the clean end
state", which reads as "everything, eventually", and the plan's own list of what
could not move was reasoned per command from whatever happened to block it that
week. Two of those blocks turned out to be solvable (`ps` and its core column,
in ABI version 8) and one turned out to be wrong in the other direction: `echo`
was deleted outright from images that have no `/bin` and no way to get one.

So the question keeps being answered from scratch, and the answers disagree.
What is missing is not another migration; it is a rule that says which commands
are not candidates at all, so the argument is had once.

The shape of the system supplies most of the rule already. A program is a file
that the shell finds, loads and runs. Everything about that sentence fails in
particular circumstances, and those circumstances are the rule.

## Decision

Three kinds of command stay linked into the shell. Everything else migrates when
there is a reason to, and needs no further argument.

**1. What the shell needs in order to be a shell.** `cd`, `exit` and `help`.
A program runs in its own thread with its own arguments and cannot change the
shell's working directory or end its session, so `cd` and `exit` are not
programs in the first place. `help` is the registry itself: a linker section
(`os/cmd/src/lib.rs`) that no loaded program can see.

**2. What serves `/dev` and `/sys`.** `ls` and `cat`. The filesystem ABI
resolves volume paths; `/dev` and `/sys` are not volumes, and `cat /dev/x` runs
a driver's status callback rather than reading bytes. Giving the ABI those two
namespaces is a genuine piece of work, and after it these two would be
candidates. Until then they stay, and they stay for the additional reason that
a board whose storage has failed is exactly when someone needs `ls` to work.

**3. What a program cannot measure without new scheduler surface.** `lscore`,
which needs a clock measured on each core, which means pinning a thread to a
core. That primitive is a large ABI surface, easy to misuse, and wanted by one
command. It stays linked, and the column stays honest.

And one rule that cuts across all three, learned the hard way: **a command is
deleted from the shell only on images that can hold the program.** That is the
`programs` feature on `thyra-shell`, turned on by `thyra-platform/root-mount`.
An image with no root has no `/bin`, and deleting its `echo` takes it away for
good.

## Consequences

The remaining candidates are ordinary: `df`, `mount`, `umount`, `mkfs`, `fsum`,
`dt`, `lsmem`, `machine`, `heartbeat`, `reboot`, the file family (`cp`, `mv`,
`rm`, `mkdir`, `rmdir`), and the board benches. Most need one ABI call each,
which is the honest cost and can be paid when the command is worth moving.

`reboot` is a candidate that is not worth moving: it never returns, so it proves
nothing about the program model, and it is the command someone reaches for when
the system is already misbehaving.

Nothing here forbids revisiting a "cannot". Two of them moved already. What the
rule fixes is the default: a command in one of the three kinds is not migrated
without a decision that says why the reasoning above no longer holds.
