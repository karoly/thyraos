# Userland over a syscall ABI, with a configurable init app

**Status:** accepted

## Context

Today the interactive shell and its command registry were carved out of
the kernel into the `thyra-cmd` and `thyra-shell` crates, but they are
still *linked into the image*: the shell walks the `.thyra_commands`
linker section directly and calls the kernel's public API, and each
command (`mkfs`, `mount`, the board benches) is a `fn(&str)` that other
crates register into the image and that calls the kernel and platform
directly. Applications, by contrast, are relocatable blobs that link
only `thyra-api` and reach the system through a fixed function table of
about twenty entries, loaded at runtime.

We want the shell to be just another app, so that the program a board
runs by default is a swappable choice: the diagnostic shell on a
headless board, a GUI shell on a high-end one, or a purpose-built
application on a product. That is the Unix and microkernel model: the
kernel exposes a service surface, everything above it is a program, and
a designated init program runs first.

## Decision

1. **The kernel exposes capabilities to apps as stable, service-shaped
   ABI calls, not internal symbols one-for-one.** The ABI is a
   versioned contract that will become the syscall surface once
   MMU-class boards isolate apps, so it stays narrow and durable:
   filesystem access, device enumeration, command registration and
   invocation, reboot, expressed as services, added incrementally as
   the shell-as-app needs them. We do not mirror kernel functions.

2. **The image runs one configurable default app (init).** After the
   kernel brings up its services, it starts a single designated init
   program selected per image: the shell, a GUI shell, or a custom
   application. Init is a general mechanism; the shell is merely its
   first user. System services (drivers, netd, the software timer)
   keep auto-spawning; init is the *user-facing* program, distinct from
   them.

3. **Commands become programs or ABI registrations, decided later.**
   The open question is whether a command like `mkfs` becomes a
   loadable program the shell execs (the Unix `/bin` model, the clean
   end state) or an app-registered callback over the ABI. This fork is
   deferred until the filesystem and exec ABI exist; it is the largest
   piece and is sequenced last.

## Consequences

- The extraction of `thyra-cmd`/`thyra-shell` is the first step of this
  direction, not a detour: it decoupled the shell from the kernel; the
  ABI decouples it from the image.
- On MMU-less boards the ABI buys a stable contract and loadability, not
  memory protection; the app boundary is a discipline there. Shaping the
  ABI like syscalls keeps the isolation future open.
- Sequencing: (1) the configurable init app, which needs neither ABI nor
  command changes and lands first; (2) grow the ABI toward services;
  (3) resolve the command-model fork; (4) the shell moves from `shell/`
  to `apps/shell` as a real app.
