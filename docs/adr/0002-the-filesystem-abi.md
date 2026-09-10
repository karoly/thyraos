# The filesystem ABI (v6)

**Status:** accepted

## Context

ADR 0001 sequenced growing the ABI toward services so the shell can
become an app. This is the filesystem slice: the calls an app needs to
list, read and write files across the `/mnt` namespace. The filesystem
and mount table live in `platform`; the ABI table is owned by the
kernel, which must not depend on `platform`.

## Decision

- **Platform installs the implementations through kernel hooks.** The
  kernel exposes `fs_*` shims that call a registered `FsHooks` table;
  `platform` installs it at setup, the same pattern as the shell's
  completer and the AMP `ps` hook. An unset hook means "no filesystem
  in this image" and returns `NoFilesystem`.

- **`extern "C"`, and a flat frozen `AbiError`.** The boundary stays C,
  because apps are separately loadable and a future MMU boundary makes
  these calls syscalls (ADR 0001). `FsError` carries payloads
  (`Io(BusError)`, `Unsupported(&str)`) that cannot cross C, so the ABI
  error is a flat `#[repr(i32)]` `AbiError` in `thyra-api` with explicit,
  frozen discriminants, named one-for-one with `FsError`, plus the
  generic `Handle`, `Timeout`, `Version`, `Inval`. The rich `FsError`
  stays internal to `thyra-fs-core` and maps onto `AbiError` at the
  boundary. The existing `ApiError` folds into `AbiError`, and the
  semaphore and event calls are retrofitted to the same errno-style
  encoding: non-negative is the result, negative is `-(AbiError as i32)`.

- **Handles, sequential, no seek.** `fs_open(path, flags)` returns a
  handle from a fixed pool; `fs_read`/`fs_write` advance a cursor;
  `fs_close` commits a write. Directories use `fs_opendir`/`fs_readdir`.
  The filesystem layer writes whole files (`create` replaces, then
  `finish`) and reads sequentially, so there is no seek and no append;
  `open` for write is create-or-replace and `close` is the commit point.
  Paths are absolute strings and there is no cwd in the ABI. Formatting
  and mounting stay shell commands, not app calls.

  Amended by ADR 0007: the paths were `/mnt/<vol>/...` and no other
  shape. They now also include the root volume, so an app reaches
  `/bin` and `/etc` on a board that has one. What did not change is the
  ceiling: the ABI resolves paths on mounted volumes, never `/dev` or
  `/sys`, which stay behind the linked commands where the driver status
  callbacks live.

- **The handle pool lives in `platform`, reclaimed by owner liveness.**
  The pool holds `Vol` cursors and writers, so it cannot live in the
  kernel. It is a fixed pool (no allocator), `OPEN_MAX = 16`, tunable.
  Each handle records its owning thread as `(index, generation)`. A
  thread that exits, faults, is killed, or whose slot is reused is no
  longer the owner, and its handles are reclaimed lazily when `fs_open`
  is under pressure. This needs one small kernel addition: a per-thread
  generation and a liveness query. Cleanup never runs in the fault path
  (the death paths run IRQ-off and cannot touch the mount lock or do
  I/O); a dead owner's write handle is abandoned, not committed, which
  is clean because littlefs publishes nothing until `close`.

## Consequences

- A first-cut `fs_read` re-walks to the cursor offset through the
  existing push-based read on each call (O(offset) per read); a
  resumable reader in the FAT and littlefs layers is a later
  optimization if a program reads large files hot.
- There is no process model yet, so a live app that never closes a
  handle leaks a slot until it dies or the pool is pressured. A future
  process model reclaims on exit.
