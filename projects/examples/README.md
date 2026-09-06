# projects/examples

Reference and demonstration images, in two kinds.

## `thyraos/`

The cross-board examples, the driver benches and the validation suite:
one crate (`thyra-examples`) whose feature-selected modules show a
single facet at a time. Build one with

```
cargo xtask run <board> --example <name>
```

(`hello`, `multicore`, `mutex`, `channel`, `shell`, `suite`, ...). With
no `--example`, a board boots straight to the shell.

## `boards/`

One app per board, each a showcase that exercises everything that board
can do: its drivers, peripherals, filesystem and network, driven from a
single image. Where `thyraos/` shows one feature per example, a board
app is the "everything this board offers" reference, and a good starting
point for a real solution on that hardware.

Each is a crate `boards/<board>/`, and a contributor's own solution is a
sibling project under `projects/`. See `boards/README.md` for the
convention.
