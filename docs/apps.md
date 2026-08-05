# Loadable applications

How to write a program that is NOT linked into any kernel image: it
lives as a file, gets loaded at whatever address the kernel picks at
runtime (on MMU-less parts included), and talks to the kernel only
through a versioned function table. `examples/hello-app` (a background
LED daemon) and `examples/top-app` (the full-screen process monitor)
are the two references; everything below is how they work.

## The model

- The app is a **separate crate** linked at address 0 with relocations
  preserved. `cargo xtask` converts the ELF into a TAP2 app image: a
  36-byte header (sizes, entry, flags), the code+data blob, and a
  distilled fixup table (absolute words, Thumb/A32 MOVW+MOVT pairs,
  64-bit words; unknown relocation kinds fail the build loudly, never
  silently).
- At load time the kernel picks a free 16 KiB block from its app pool,
  applies the fixups for that base, syncs the caches so fresh bytes are
  executable (`BootInfo::sync_code`), and spawns the entry as a normal
  thread. This is the classic MMU-less contract: "you need N KiB, you
  run at this address", decided by the loader, never by the app.
- The whole app (code + data + bss + its stack, default 4 KiB) must fit
  one 16 KiB block. Two blocks exist (`kernel::loader::APP_BLOCK`,
  `MAX_APPS`); grow them there if your board has RAM to spare.

## Writing an app

Crate layout, complete (`examples/hello-app` is exactly this):

```toml
[package]
name = "my-app"
version.workspace = true
edition.workspace = true

[dependencies]
thyra-api = { path = "../../api" }   # the ONLY dependency

[[bin]]
name = "my-app"
path = "src/main.rs"
```

```rust
#![no_std]
#![no_main]

use thyra_api::{Api, ThyraApi};

#[no_mangle]
pub extern "C" fn app_main(raw: *const ThyraApi) {
    // SAFETY: the loader passes the kernel's live table.
    let Ok(api) = (unsafe { Api::from_raw(raw) }) else {
        return; // kernel older than this app was built against
    };
    api.print("hello from a loadable app\n");
    loop {
        api.led_set(1, true);
        api.sleep_ms(250);
        api.led_set(1, false);
        api.sleep_ms(250);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
```

Rules that follow from the model:

- **Everything crosses the table.** No `thyra-kernel` dependency, no
  direct MMIO: `Api` wraps the raw `ThyraApi` entries (print, ticks,
  sleep, yield, semaphores, event flags, LEDs, key input, sys/thread
  introspection, core topology, peer thread tables). Statics are fine;
  they are part of the blob and get relocated like everything else.
  There is no heap.
- **Version handshake**: the app's build stamps the current
  `thyra_api::API_VERSION` into its header as a minimum; the loader
  refuses to run it on an older kernel, and `Api::from_raw` double-
  checks at entry. The table itself is append-only `#[repr(C)]`, so
  old apps keep running on newer kernels forever.
- **Daemons**: export the marker and the shell will background you
  automatically (the prompt returns; `kill <id>` stops you):

```rust
#[no_mangle]
#[used]
pub static THYRA_DAEMON: u8 = 1;
```

- **Interactive apps** own the console until they exit; read keys
  non-blocking with `api.key()` (see top-app for a full ANSI TUI).

## Building it

`xtask` owns the special build: base-0 linker script
(`examples/tapp.ld`), `--emit-relocs`, static relocation model, always
`--release` (debug builds don't fit the block). Register your crate in
`xtask/src/main.rs` next to the two existing lines in `build()`:

```rust
let my_path = build_tapp(p, release, "my-app", "myapp");
```

Every `cargo xtask build/run/test <target>` then produces
`target/myapp-<target>.tap` alongside `hello-*.tap` and `top-*.tap`.
The host-side `.tap` suffix is decoration for your file manager and
nothing more: **the loader identifies apps by their `TAP2` magic, not
by name**. Files on device are conventionally extensionless (`hello`,
`top`), because the file name IS the command name.

## Getting it onto the target and running it

- **Any board with removable media**: copy the app image onto a FAT
  card from your host (the XMC's microSD, for instance; the target
  mounts it read-only), named exactly as you want to type it.
- **DISCO (eMMC)**: `mkfs yes` writes the demo volume with the current
  `hello` and `top` baked in (`fs::mkfs_demo_with` takes extra files;
  add yours there to ship it on-device).
- **Run it**: programs on disk ARE shell commands. `mount`, `cd
  /mnt/<vol>`, then type its name. Trailing `&` backgrounds a
  foreground app; daemons background themselves; `top` shows it by
  name; `kill <id>` ends it and the loader reclaims the block.
- **On a peer core**: `spawn /mnt/<vol>/myapp` streams the file over
  the AMP control channel into the OTHER core's loader (its own base
  choice, its own pool); `rkill` stops it there.
- **QEMU / no media**: `apprun` runs a build-time embedded copy of the
  same bytes, exercising the identical loader path.

## Building an OS image that can load apps

The loader is part of the portable kernel; an image needs three things
to run apps from disk:

1. **A block device + filesystem**: register your storage in
   `kernel::dev` (a `BlockOps` pair) and mount it; the examples' shell
   does this for the DISCO eMMC and XMC microSD, and its command
   fallback resolves bare words against `/mnt` so apps execute by name.
2. **The ABI hooks you want apps to have**: `api::set_led_hook` gives
   `led_set` a meaning on your board; `api::set_peer_table_hook` feeds
   `peer_thread_info` on AMP parts. Unset hooks report cleanly (the
   API returns an error; hello prints "no LED here" and idles).
3. **Nothing else**: `BootInfo::sync_code` is already wired per arch,
   and the app pool is a kernel static. Without a shell you can drive
   `kernel::loader::Loader` directly: `feed()` it bytes from any
   source (a flash region, a network stream), then
   `finish(name, prio)` spawns it; this streaming API is exactly what
   the shell and the AMP remote-spawn use.

## Reference: the TAP2 image format

Header of nine little-endian u32s: magic `TAP2`, arch (1 = ARM Thumb,
2 = aarch64, 3 = riscv64), minimum API version, blob length, bss
length, stack length, entry offset, relocation count, flags (bit 0 =
daemon). Then the blob, then `reloc_count` fixups of 16 bytes each
(kind, offset, value): fixups come last so a streaming loader can
apply them after the blob is in place. The converter lives in
`xtask/src/tapp.rs`, the loader in `kernel/src/loader.rs`; the two
share the constants.
