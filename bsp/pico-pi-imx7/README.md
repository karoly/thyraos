# TechNexion Pico-Pi i.MX7D

NXP i.MX7D: 2× Cortex-A7 (ARMv7-A, 32-bit) + 1× Cortex-M4. First
**ARMv7-A** target: `arch/armv7a` is a new arch crate (aarch32 boot,
eight-entry vector table, banked per-mode stacks, GICv2 reuse). The
kernel itself needed no changes.

- **Console**: **UART5** at `0x30A7_0000` → the on-board FTDI FT232R,
  **115200 8N1** (`picocom -b 115200 /dev/ttyUSB0`). This is the same
  port U-Boot and Linux (`/dev/ttymxc4`) use, so it is already clocked
  and muxed at hand-off; the driver only moves bytes. Transmit waits on
  the FIFO are bounded and drop the byte rather than block forever, so a
  missing character means the TxFIFO stopped draining (see the gotchas).
- **Boot**: the board owns itself. The vendor Linux is gone and the
  eMMC carries U-Boot 2024.01 built from source, which loads ThyraOS
  with no host attached. Two ways in:
  - `cargo xtask run pico [--example NAME]`: a RAM-only load for the
    edit/test loop. `loady 0x80800000`, transfer, `dcache flush`,
    `icache off`, `go`. Storage is untouched, so a power cycle brings
    back whatever is installed.
  - `cargo xtask install pico [--board-app]`: the same Y-modem
    transfer, then `fatwrite` to the eMMC's FAT32 partition as
    `thyra.bin`, which the saved `bootcmd` loads. Then it resets so the
    boot chain proves itself. Only the console is used, so this needs
    no USB gadget and no root.
- **eMMC layout**: everything the bootloader needs lives in raw sectors
  below the partition, never as a file inside it.

  | Region | Sector |
  |---|---|
  | SPL, IVT magic `d1 00 20 40` | 2 to 79 |
  | `u-boot.img` | 138 (`0x8a`) to 1190 |
  | U-Boot environment | 1536 to 1551 |
  | FAT32 partition, holds `thyra.bin` | 8192 onward |

  Sector 138 is not a choice: this build sets `CONFIG_SPL_FS_FAT` off
  and `CONFIG_SYS_MMCSD_RAW_MODE_U_BOOT_SECTOR=0x8a`, so the SPL reads
  the main U-Boot from that raw sector and never looks at a filesystem.
  Leave U-Boot on the FAT instead and the board prints the SPL banner,
  then hangs with no serial-download fallback, which reads as dead.
  Keeping the bootloader out of the filesystem is also what makes the
  partition safe to reformat: the block device declares those 8192
  sectors `reserved` and `mkfs` will not cross them.
- **This U-Boot is a minimal build**, so two commands you would reach
  for are missing. `CONFIG_CMD_BOOTD` is off, so there is no `boot`;
  say `run bootcmd`. There is no watchdog or sysreset driver either, so
  `reset` prints `resetting ...` and returns to the prompt without
  doing anything. Only ThyraOS can reset this board from software, by
  driving WDOG1 itself.
- **Timer**: ARM generic timer, **CNTFRQ = 8 MHz** (measured), driving
  the 100 Hz tick.
- **Clock**: the A7s run at **792 MHz**. `lscore` measures this rather
  than reporting the constant: it counts CPU cycles with the PMU across
  a fixed window of the generic timer, which is clocked independently of
  the core. On silicon that reads **791.99 MHz** against the 792 MHz the
  SoC device tree and U-Boot both state.
- **Reset**: `reboot` drives WDOG1 (`0x3028_0000`); verified on hardware.
  It lands back in U-Boot, which autoboots the installed `thyra.bin`
  after a 5 s countdown. Handy during bring-up: hold the console busy
  during that window and you have a `=>` prompt without unplugging
  anything.
- **GIC**: GICv2, distributor `0x3100_1000`, CPU interface `0x3100_2000`.

## Gotchas found on silicon

All fixed in-tree. Several of these produce a *totally silent* hang, so
they are worth reading before porting the next A-profile board.

- **Never `dcache off` before `go`.** U-Boot's `dcache_disable()` clears
  `SCTLR.M` as well as `SCTLR.C`, so it turns the **MMU** off, not just
  the cache. With the MMU off ARMv7-A treats all memory as
  Strongly-Ordered, where `LDREX`/`STREX` is UNPREDICTABLE, and that is
  what every Rust atomic RMW compiles to (`Task::spawn`'s `taken.swap`,
  the tick counter, the scheduler). They spin forever, with no fault and
  no output. Use `dcache flush` instead and inherit U-Boot's mapping.
- **The flush is mandatory, not hygiene.** Instruction fetch does not
  snoop L1D on a Cortex-A7, so the freshly `loady`-ed image must be
  written back to DRAM before `go` branches into it. Verify with
  `md.l 0x80800000 4` *after* the flush; before it, the read comes from
  the D-cache and cannot fail.
- **UART TX readiness is `UTS.TXFULL` (`0xB4`, bit 4), not `USR1.TRDY`
  (bit 13).** `TRDY` only asserts once the TxFIFO drops *below*
  `UFCR.TXTL`, and U-Boot leaves `TXTL` at 0 (a level the FIFO can never
  fall below), so `TRDY` reads 0 forever on an idle port and polling it
  wedges the console on its first character. U-Boot and Linux both avoid
  `TRDY` for this reason. (`USR1` reads `0x250` on an idle port: RRDY,
  RXDS, AWAKE; no TRDY.) The driver also bounds the spin, so a wrong
  status bit can never again hang the whole system.
- **The physical-timer PPI is 29, not 30.** U-Boot hands off in *Secure*
  SVC, where the CP15 `CNTP_*` registers drive the **secure** physical
  timer (PPI 29). PPI 30 is the non-secure timer, the right answer for
  aarch64/EL1, which is where the constant was inherited from. With only
  30 enabled the tick never arrives, the idle loop is never preempted,
  and tasks never run even though they spawned fine. `arch/armv7a`
  enables both and accepts either.
- **`go` does not pass a device tree.** It calls the image as
  `entry(argc, argv)`, not with the ATAG/machine/DTB triple a Linux
  kernel gets, so `r2` is junk. `boot.s` passes 0 for `dtb`.
- **Every mode that can take an exception needs its own stack**: IRQ,
  ABT, UND *and* FIQ. A handler entered on an unset `SP_fiq` crashes
  inside the crash handler.
- **AAPCS in the IRQ path**: realigning `sp` to 8 and then pushing a
  single register puts it back to 4, and LLVM does emit `LDRD`/`STRD` in
  the handler. Push a pair.

- **A previously started M4 outlives the A7's reboot.** DDR keeps its
  contents and the SRC keeps the M4 enabled, so a chainloaded fresh A7
  meets a core still pushing into a ring whose indices the new boot
  knows nothing about: the pump then forwards stale DDR forever and
  floods the console (which also wrecks the suite's timing cases). The
  A7 now holds the M4 in reset and re-initializes the ring at boot;
  `core start` brings it up matched with the running image. Same lesson
  as the DISCO zeroing its shared-SRAM flags on every boot.
- **U-Boot hands off with the D-cache OFF.** Every dependent memory
  access measured a flat 805 cycles regardless of footprint (even 1 KiB,
  which would live entirely in L1), the signature of `SCTLR.C` clear.
  Enabling I+D caches under the inherited translation tables
  (`thyra_arch_armv7a::enable_caches`, called first thing in `kmain`)
  dropped memory to 166 cyc/access, the context switch from 13908 to
  3294 cycles and suite soak throughput from 21k to 92k iterations:
  the single largest performance fact of this port. Also measured while
  here: OCRAM (0x0090_0000, 128 KiB, verified against `imx7s.dtsi`) has
  the SAME latency as DDR through this fabric, cached and uncached, so
  kernel data gains nothing from living there (`memlat` in the suite
  reproduces all of this).

## Bring-up technique

When a new A-profile board is silent, drop a byte straight into `UTXD`
(`base + 0x40`) with **no readiness poll**; polling is precisely what
hangs when a base is wrong or a peripheral is clock-gated:

```rust
unsafe { core::ptr::write_volatile((base + 0x40) as *mut u32, b'A' as u32) }
```

Markers at the first Rust instruction, after `init_cpu`, and after
`console::register` localise the failure to one stage in a single boot.
That is how the `TRDY` hang above was found: `A B C` printed, the banner
did not.

## Recovering a wedged board

The FTDI's DTR/RTS are **not** wired to reset, so there is no remote
reset; iterating costs a physical unplug/replug of the USB cable.

- If the console is silent but emits a periodic `C`, U-Boot is sitting in
  a Y-modem receive (`loady`). Send **8× CAN (`0x18`)** to cancel it and
  the `=>` prompt comes back.
- To interrupt autoboot, spam **CR**, not a printable character. CR stops
  the countdown, re-prints `=>` so the catch is detectable, and leaves no
  junk on the command line. A printable key can be swallowed by a stray
  `loady` as transfer payload.

## Status

A7 side boots: console, vectors, preemptive 100 Hz scheduling, caches
on, the interactive shell over UART5, and the full validation suite at
64/64. The M4 side boots too: its own ThyraOS instance runs from DDR
(image embedded in the A7's, copied to `M4_IMAGE_ADDR`), started,
stopped and restarted by the A7 through the SRC (`core` shell command,
the same vocabulary as the DISCO's peer control;
SP/PC planted at OCRAM_S 0x0018_0000, `SRC_M4RCR` bit 0 clear + bit 3
set, facts from U-Boot's `imx_bootaux.c`). Its console rides a
NON-coherent log ring (`drivers::ncring`): the M4 writes uncached, the
A7 pumps it with explicit invalidate/clean, head and tail on separate
cache lines. The M4 core clock is MEASURED at 240 MHz (heartbeat
cadence against the host clock). Still to come: the MU mailbox as a
doorbell, cross-core channels (the `ps` view and `spawn` onto the M4), and the
validation suite running on the M4 itself.

`lsmem` lists only what has been verified against the SoC device tree or
the board itself. The i.MX7's remaining on-chip RAMs (OCRAM_S, OCRAM_EPDC,
OCRAM_PXP) and the M4's TCMs are deliberately absent until checked
against the reference manual, the same rule that kept every other fact
in this file honest.
