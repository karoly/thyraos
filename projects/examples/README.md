# projects/examples

Reference and demonstration images, in three kinds.

## `thyraos/`

The cross-board examples, the driver benches and the validation suite:
one crate (`thyra-examples`) whose feature-selected modules show a
single facet at a time. Build one with

```
cargo xtask run <board> --example <name>
```

(`hello`, `multicore`, `mutex`, `channel`, `shell`, `suite`, ...). With
no `--example`, a board boots straight to the shell.

## `homelink/`

A solution rather than a demonstration: the 433 MHz remote the
STEVAL-FKI433V2 exists to be, and the app the `l053` image runs. It sits
here rather than under `boards/` because it is not a tour of what the
hardware offers -- the board has one radio and one job -- and not under
`thyraos/` because the part it runs on holds neither the shell that
crate boots to nor the drivers it carries.

Shape: a crate exposing `spawn_all(core, cluster)`, named by what it
does, which one board's image selects by feature.

## `boards/`

One app per board, each a showcase that exercises everything that board
can do: its drivers, peripherals, filesystem and network, driven from a
single image. Where `thyraos/` shows one feature per example, a board
app is the "everything this board offers" reference, and a good starting
point for a real solution on that hardware.

Each is a crate `boards/<board>/`, and a contributor's own solution is a
sibling project under `projects/`. See `boards/README.md` for the
convention.
