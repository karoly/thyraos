# Per-board showcase apps

One crate per board, `boards/<board>/`, whose image exercises the full
feature set of that hardware: every driver the board tree declares, the
filesystem on its storage, its network link, and its silicon benches,
reachable from one running image.

Convention (established by `pico`, the first one):

- The crate provides `pub fn spawn_all(core, cluster)`, the entry the
  board's image calls (the same shape `thyra-examples` exposes), and
  registers its commands with `thyra_cmd::command!`. Its `spawn_all` must
  call `thyra_kernel::task::spawn_registered` so the platform userland
  comes up (the exec fallback that runs `/rom/...` and `/mnt/...`
  programs, tab completion, the filesystem ABI, the network daemon); it
  adds its own welcome tour task alongside.
- Many features already live in the board's bsp and in `thyra-platform`
  and are in the image regardless; the app is the curated front door to
  them, not a reimplementation.
- The board's bsp declares an optional `board-app` feature depending on
  the crate, and its `main.rs` uses the app's `spawn_all` when selected.
- Build it with `cargo xtask run <board> --board-app`. Without the flag a
  board still boots to the plain shell; the showcase is opt-in.

Boards with an app: `pico`. The rest are added over time.
