# Per-board showcase apps

One crate per board, `boards/<board>/`, whose image exercises the full
feature set of that hardware: every driver the board tree declares, the
filesystem on its storage, its network link, and its silicon benches,
reachable from one running image.

Convention (to be filled in as each board's app is written):

- The crate provides `pub fn spawn_all(core, cluster)`, the entry the
  board's image calls (the same shape `thyra-examples` exposes), and
  registers its commands with `thyra_cmd::command!`.
- It depends on `thyra-examples` (`../thyraos`) for the shared pieces it
  wants to reuse, on the board's drivers, and on `thyra-platform` for
  the file and device userland.
- The board selects it in place of the generic examples crate; the exact
  build switch is settled when the first board app lands.

This directory is the home for that work; the apps are added per board
over time.
