# The Neutron N1-16 register recipe, from the vendor's own compiler

How a convolution is programmed on the MCX N947's eIQ Neutron N1-16,
derived without disassembling any binary. NXP's eIQ Neutron SDK 3.2.3
ships a compiler (`neutron-compiler`) whose sequencer mode emits, as
readable text, the exact sequence of register writes the hardware
performs. Converting a known one-layer model and reading that dump
gives the register interface as a vendor assertion, to be confirmed on
silicon.

Every claim here is one of: a vendor assertion (what the tool printed),
a verified finding (what the board did, cited), or a bet (what a board
experiment will settle).

## The target

The MCX N94x accelerator is compiler target `mcxn94x`, internal name
`n010c`: a **Neutron-C** part (no on-NPU controller, so the Cortex-M33
is the controller), 4 compute pipes of 4 MACs each (the 16 of the
N1-16), hardware version 1 (vendor assertion, `neutron-compiler
--dump-target mcxn94x`).

Neutron-C means the compiler emits two things the runtime consumes:
**microcode** (a command sequence) and **weights** (rearranged filter
and bias bytes). The kernels are not shipped in the model; they are the
Cortex-M33 code (NXP's `libNeutronFirmware.a`, one function per
operator). So a native runtime either interprets the microcode and
programs the registers itself, or feeds the sequencer bytecode to the
hardware sequencer.

## The two execution models

The compiler offers two lowerings for the same model:

- **Standard microcode**: a list of `CALLARGS <kernel>` microinstructions
  (`Pad`, `Conv2DStandardV2`, ...) with their arguments (dims, strides,
  pointers, `dequant`, `format`). NXP's M33 firmware walks this list and
  each kernel programs the block's registers. A native runtime
  reimplements those kernels.
- **Sequencer bytecode** (`--use-sequencer`): a flat stream of
  `(register, value)` writes that a hardware component called the
  sequencer consumes directly, "a stream of encoded instructions that
  programs Neutron's hardware registers" (NXP, NeutronCompilerUserGuide).
  A native runtime places this stream and the weights in SRAM, points
  the block at them and kicks. Pad is not sequenceable and falls back to
  the M33.

## The convolution recipe

Converting a 5x5x1 INT8 input through one 3x3 filter, stride 1, VALID
padding, to a 3x3x1 output, the sequencer emitted this write sequence
(vendor assertion; `regAddr` is the sequencer's logical register index,
and for the control registers it equals the byte offset divided by 4,
confirmed against the board scan below):

| regAddr | name | value | reads as |
| --- | --- | --- | --- |
| 1 | FORMAT | 0x070F0110 | tensor element format |
| 2 | LENGTH | 0x000C0004 | run length fields |
| 131 | WEIGHTBASE | offset 0 | filter base in the weights blob |
| 132 | BIASBASE | offset 48 | bias base |
| 133 | SHIFTBASE | offset 0 | per-channel shift base |
| 134 | SCALEBASE | 0x30000000 | per-channel scale base |
| 7 | RELUCTRL | 0 | activation control |
| 8 | DEQUANT | 0x4B0D1F30 | the rescale (scale + shift) |
| 9 | BATCH | 3 | output rows |
| 10 | RESCTRL | 0 | result control |
| 11 | RES_Y | 0x2000000C | output height field |
| 12 | RES_X | 4 | output width field |
| 15 | FLUSH | 1 | flush the result |
| 17 | WEIGHTCTRL | 0 | weight decode control |
| 18 | CIRCADDR | 0 | circular buffer address |
| 40 | CANVAS_SIZE | 0x00020001 | the data-canvas geometry |
| 41 | CANVAS_READ_CONV | 0x00010003 | |
| 42 | CANVAS_LOAD_PAD | 0x80000000 | |
| 43 | CANVAS_LOAD_Y | 0x01000008 | |
| 44 | CANVAS_LOAD_X | 4 | |
| 45 | CANVAS_LOAD_BATCH | 0 | |
| 46 | CANVAS_LOAD_OUTER_BATCH | 0 | |
| 47 | CANVAS_SECONDARY_READ | 0 | |
| 192 | DATABASE | 0x20000000 | activation base in SRAM |
| 224 | RESBASE | 0x10000000 | result base in SRAM |
| 0 | (CTRL/kick) | 7 | starts the job |
| 254 | (sync) | 0 | |
| 16 | | 130 | post-job |
| 255 | (status/identity) | 0 | |

The base and canvas registers (131 to 134, 192, 224, 40 to 47) are a
separate bank the sequencer programs internally; the board scan below
does not see them as directly CPU-writable, which is consistent with
their being sequencer-side.

## What the board already confirms

`npu mask` on the FRDM-MCXN947 (2026-09-15, MEASURED) found the
directly CPU-writable registers at byte offsets that, divided by 4,
match the sequencer's control-register indices exactly: 0, 1, 2, 7 to
12, 15 to 22, and 255 (the identity word 0x21040733 at +0x3fc). `npu
trigger` found writing register 0 (byte +0x00) starts a job and the
status appears at +0x000 with a result word at +0x0d4. So `regAddr N`
is byte offset `N*4` for the control set, and register 0 is the kick,
matching the recipe.

## The bets left for silicon

1. Whether the N1-16 exposes the hardware sequencer to the M33, and
   through which register the bytecode base and the sequencer kick are
   given. If yes, the native runtime is: stage bytecode + weights in
   SRAM, program the base, kick, wait, read. If no, the runtime
   reimplements the standard-microcode kernels against the control
   registers directly.
2. The physical location of the canvas and base registers, if the
   standard path is needed: resolved by the MPU-trap oracle run
   (run NXP's firmware with the 4 KiB window no-access and log accesses)
   or by writing the recipe's values on the board and correlating.
3. The exact field encodings (FORMAT, LENGTH, DEQUANT, the CANVAS set),
   read off enough converted layers of varied shape to generalise.

## The physical map, from the oracle run (2026-09-16)

A first native attempt (2026-09-15, a probe command since removed)
replayed the recipe at `regAddr * 4` and the block ran but computed
nothing, because the base pointers are not there. The oracle run settled it: NXP's runtime was
run with the accelerator's 4 KiB window read-only in the MPU, so every
store it made took a MemManage fault that the arch's `mmio_trace`
logged and emulated (159 writes for the 12-job convolution, all
decoded, none dropped; the run was unaffected). Matched by value
against the sequencer dump, every logical register has a physical word.
MEASURED:

| logical | name | physical word (byte offset) |
| --- | --- | --- |
| 0 | kick, and the status | 0 (+0x000) |
| 1, 2 | FORMAT, LENGTH | 1, 2 |
| 131, 132, 133, 134 | WEIGHTBASE, BIASBASE, SHIFTBASE, SCALEBASE | 3, 4, 5, 6 (+0x00c to +0x018) |
| 7 to 12 | RELUCTRL, DEQUANT, BATCH, RESCTRL, RES_Y, RES_X | 7 to 12 |
| 15 | FLUSH | 15 (+0x03c) |
| 16 | mode: 2 for CPU-driven, 0x82 sequencer | 16 (+0x040) |
| 17, 18 | WEIGHTCTRL, CIRCADDR | 17, 18 |
| 40 to 47 | the CANVAS set | 40 to 47 (+0x0a0 to +0x0bc), write-only |
| 192 | DATABASE | 64 (+0x100) |
| 224 | RESBASE | 96 (+0x180) |
| 22, 254, 255 | sequencer bookkeeping, identity | never written |

So the control registers and the canvas set sit at `N*4` (the canvas
ones are write-only, which is why the read-back scan of 09-15 missed
them), the four base pointers are words 3 to 6, and DATABASE and
RESBASE are the two live words that scan found at +0x100 and +0x180.
The runtime never touches +0x4c; that word starts a job with whatever
is configured and was a false lead.

Three more facts the trace and the native runs settled:

- **The status word.** Writing 0xF to word 0 kicks; the kick bits read
  back while the job runs (up to about 110 polls of the status word
  for one tile here) and clear when it is done. Bit 31 is an error
  flag, not a done bit: a clean job leaves 0, and the 0x8000000b the
  09-15 probe saw was a job kicked with a bad configuration.
- **SHIFTBASE.** The runtime writes the literal 0 when a layer has no
  shift table; the same 0 in DATABASE means "input plus 0". A replay
  must not relocate a zero SHIFTBASE.
- **Nothing else.** A trace of the whole peripheral space during the
  runtime's init, prepare and run shows one write outside the window:
  its own clock enable in `AHBCLKCTRL3` (a plain write of 0x00200000,
  which also clears that register's other bits). No bus-security,
  interrupt or priority setup; completion is polled.

## The completion interrupt (2026-09-16)

The block's interrupt is NVIC line 97, and bit 0 of the mode word
(+0x40, the word the vendor runtime writes as 2 for the CPU-driven
path) enables it: with the word at 3, the line rises at every job's
completion, the status word already reading done. Found by ORing one
bit at a time into the mode word at program start and counting the
line's firings over a 64-window run (MEASURED, FRDM-MCXN947): bit 0
gave one firing per armed window, every other bit none; the words
19 to 22 gave none at either 1 or all-ones. Nothing acknowledges the
interrupt at the block; the driver masks the line in the handler and
unmasks it before the next wait, and the next kick drops it. The vendor
runtime never sets the bit and polls.

## The native convolution (2026-09-16)

With that map, `thyra_drivers::mcxn::npu::run_program` replays the
compiler's sequencer program through ThyraOS's own driver, relocating
the base pointers into buffers it owns and polling word 0 after each
kick. `npunxp native` on the FRDM ran the 16-channel 8x8 convolution,
12 jobs, status clean, and its output equals what NXP's runtime
produces: the same nine bytes off by one against the host CPU golden,
the block's own rounding. It takes 223 us for the 294,912 MACs, against
54,500 us for the M33 reference and the block's 122 us bound (MEASURED;
the gap to the bound is twelve jobs of programming and polling). No
NXP code runs on the board; the compiler's program and weights are the
only vendor artifacts, and they are data.

What the accelerator is for in practice, with these numbers, is
[os/drivers/src/mcxn/npu.md](../../os/drivers/src/mcxn/npu.md). The
reproduction is in [tools/neutron](../../tools/neutron/README.md).
