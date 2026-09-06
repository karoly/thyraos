# Your application

This repository checkout maintains **one application**: the crate in
`apps/application/`. It ships as a hello-world template: replace its tasks with
your own, add your dependencies to `apps/application/Cargo.toml`, and run it:

```sh
cargo xtask run disco            # your app is the default, no flags
cargo xtask run aarch64          # same app on QEMU
cargo xtask run disco --example shell   # run a demo from images/ instead
```

An application (`src/main.rs`) is `#[task]` functions plus one line of
mechanism:

```rust
#![no_std]
use thyra_kernel::prelude::*;

// Without `on = …` every core runs its own copy (AMP semantics);
// pin to core 0 for exactly one greeting.
#[task(prio = 2, stack = 4096, on = core(0))]
fn main() {
    kprintln!("Hello, world!");
}

thyra_kernel::app!();   // the spawn hook + link anchor
```

Good to know:

- **Placement**: omitting `on = …` means `Placement::Any`: on a
  dual-core AMP board like the DISCO, *each* kernel image spawns its own
  copy (you'd see two greetings). Use `core(N)` / `cluster(N)` to pin, or
  lean into `Any` for symmetric per-core work.
- **Lifecycle**: a task that returns simply exits and is reaped;
  long-running tasks `loop`. Add more `#[task]` functions as your program
  grows; every annotated function runs, on whatever core its placement
  names.
- **A quiet console is a healthy console**: after your tasks go idle,
  nothing prints. The kernel's uptime heartbeat is opt-in chatter for
  bring-up debugging: `timer::set_heartbeat(true)`, or `heartbeat on`
  in the shell example.

## How it builds

Platform images declare two optional application sources and default to
yours:

```toml
[features]
default = ["application"]           # apps/application/ (yours)
application = ["dep:application"]
images = ["dep:thyra-images"]   # selected by `--example NAME`
```

`cargo xtask run <target>` builds the platform with default features;
`--example NAME` builds with `--no-default-features -F examples
-F thyra-images/NAME`. Either way the linked application's `spawn_all`
reaches the kernel through `BootInfo`, and at boot the kernel walks the
`.thyra_tasks` linker section and spawns every `#[task]` whose placement
matches the core. On the DISCO both AMP images (M7 + M4) build with the
same selection, so placements like `on = cluster(1)` resolve consistently.

## Adding the shell to your application

The diagnostic shell is the `thyra-shell` crate, a client of the
kernel's public API rather than part of it. Opt in from
`apps/application/Cargo.toml`:

```toml
thyra-shell = { path = "../../shell" }
```

Nothing in a bare application calls into the shell, so anchor its
self-registered task once, so the linker keeps it:

```rust
#[used]
static _SHELL: fn() = thyra_shell::anchor;
```

That gives you the console with the builtins (`help`, `ps`, `stacks`,
`kill`, `uptime`, `heartbeat`, `echo`). To add your own commands, depend
on the tiny `thyra-cmd` crate (the command registry, no kernel or shell
pulled in) and declare them from anywhere in your code:

```toml
thyra-cmd = { path = "../../cmd" }
```

```rust
thyra_cmd::command!("mode", "get/set the operating mode", |args| {
    kprintln!("mode: {args}");
});
```

Commands self-register through the `.thyra_commands` linker section;
same pattern as `#[task]`, no list to maintain.

If you ever need *several* applications in one checkout, that's the point
to design a selection mechanism, deliberately not built before the need
exists.
