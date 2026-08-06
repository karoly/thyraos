# Hardware and debugging rules

Cross-cutting rules established by failures on this hardware.
Board-specific traps live in each `bsp/<name>/README.md`; connection
and cabling is in [boards.md](boards.md).

## Facts and evidence

- **Never trust remembered register maps.** Take every register
  offset, pin function and clock-tree fact from a vendor CMSIS header,
  a vendor device tree, or a reference manual, at the moment of
  writing. Two ports here carried "known" offsets that were uniformly
  wrong by a constant.
- **Measure, don't assume.** The XMC's boot ROM leaves 36.6 MHz where
  its documentation implies 24. U-Boot hands the i.MX7 over with the
  D-cache off, costing 4x on everything. Core clocks are measured
  against an independent reference, and `lscore` reports the measured
  value rather than the configured constant.
- **Report evidence, not table entries.** `lscore` probes peer cores
  live rather than echoing the board table; a stopped core says
  "silent", not what the config wishes.

## Hardware protocols

- **Pad configuration is part of the protocol.** The DISCO's eMMC ran
  for hours on reset-default pads, then desynced mid-block until slew
  rate and pull-ups matched the vendor BSP. If a bus works "mostly",
  suspect the pads, not the protocol engine.
- **Wait states and readiness bits differ per vendor.** The i.MX UART's
  actual TX-ready bit is not the obvious one; the XMC's status bits only
  latch if their enable register is set first. Bound every readiness
  poll so a wrong bit costs a dropped byte, never a wedged system.
- **Shared memory outlives a reboot, and so can a peer core.** A
  restarted primary meets whatever the previous life left behind:
  stale flags, a still-running companion core, ring indices from a
  different image. Re-initialize the shared area and take the peer's
  lifecycle in hand at boot, or the first pump you start will forward
  garbage forever.
- **A soft restart must undo everything a hard reset undoes.** Reviving
  a core by jumping to its reset vector fails five separate ways until
  MPU regions, NVIC enables and pendings, system-exception pendings,
  CONTROL, and PRIMASK are all returned to reset state. The list in
  `armv7em::restart` was assembled one silicon failure at a time.
- **Ask the silicon how much hardware there is.** MPU region counts
  (8 vs 16), GIC line counts: read the ID register instead of assuming
  the smallest family member. A hardcoded 8 left threads unguarded.

## Debugging method

- **When something worked and now doesn't, ask "what changed in the
  path" first.** Bisect by bypassing the changed link, not by reading
  every layer's logs. A working state from minutes ago is data.
- **Byte markers beat debuggers at bring-up.** On a silent new board,
  write a byte straight to the UART data register with no readiness
  poll, at three points in boot. The marker that does not appear names
  the failing stage.
- **Make the failure path fast.** An identification loop that retries
  for minutes against absent hardware looks exactly like a hang. Fail
  in seconds, print what happened, let the caller retry.
- **Background work distorts measurements.** A priority-1 calibration
  task makes timing tests fail only when the suite runs early.
  Real-time claims need a controlled system state; the harness waits
  for boot-time work to finish before driving the suite.
- **Never test a console with the console.** When the instrument is
  also the subject, every failure looks the same: silence. Keep the
  working path alive beside the one under test; print each address
  BEFORE touching it, so silence names the culprit; and run the probe
  at a priority the workload cannot starve, or it never speaks at
  all.
- **When the trigger is slower than the quantity, you measure the
  trigger.** Timing interrupt latency with a byte sent in UART
  loopback yields the character time (86.8 us at 115200 baud) on a
  board whose latency is 2.3 us. Trigger with something that asserts
  in a cycle, such as unmasking a condition already true, and confirm
  the peripheral is idle before each sample.
- **A 16550 is not always a 16550.** The Synopsys DW APB variant
  raises a busy-detect interrupt that draining the FIFO does not
  clear; only reading its own status register does. Pair that with an
  interrupt controller that latches sources, as T-Head's PLIC does,
  and one unacknowledged condition becomes a handler that runs
  forever. Check the compatible string before assuming the register
  map you know.
- **Bound an observation in time, never in iterations.** A fixed loop
  count measures how fast the observer spins, not whether the event
  happened: 200 yields on an idle core retire before a secondary has
  taken an IPI, so the test fails while the kernel is correct. Sample
  against a tick deadline.
- **A feature the hardware does not need must cost it nothing.** An
  unconditional big kernel lock costs a single-core board 7 us per
  context switch for mutual exclusion masked interrupts already
  provide. Nothing fails, because nothing is incorrect. Gate such a
  mechanism on a flag the image sets once, and assert the
  biconditional in a test, so neither "on where it is useless" nor
  "off where it is required" can hide.
- **Measure on every target, not the newest one.** A change developed
  and validated on a four-core A55 regressed three Cortex-M boards
  while being correct everywhere.
- **An explicit item silently beats a glob import.** A module-scope
  `pub fn unprotect_stack(_) {}` beside `pub use imp::*` shadows the
  re-exported one with no warning. When a re-exported function appears
  to do nothing, grep the module for a second definition before
  suspecting the hardware.

## Serial consoles (host side)

- **macOS reverts termios when the last fd closes.** Run `stty` while
  holding the port open, or the settings are gone before the first
  read. A wrong rate is indistinguishable from a dead board.
- **Give reads a timeout at the termios level** (`min 0 time 5`), or
  every "wait for X" loop is a potential infinite block.
- **Design output for lossy consoles.** The DISCO's onboard ST-LINK VCP
  drops bytes under load. Machine-readable lines with stable ids merge
  across repeated runs, and a compact summary line (the suite's hex
  fail mask) survives where sixty verbose lines do not.
- **Two readers on one tty each get half the bytes.** Check `lsof`
  before blaming the target.

## Kernel design rules that earned their keep

- Every wait bounded; every fallback loud. A boot that cannot reach its
  clock target says so and continues on the safe clock.
- Every vector has a real handler; unhandled interrupts are reported
  and masked, once, instead of livelocking silently.
- Blocking primitives follow one contract (mark, block, retry outside
  the critical section) so two context-switch models behave identically.
- Facts the kernel cannot know stay behind registered hooks (LED,
  peer probe, peer tables, command fallback): the kernel never grows
  board knowledge.
