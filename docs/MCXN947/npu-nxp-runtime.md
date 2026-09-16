# The NPU runs, through NXP's runtime, under ThyraOS

The eIQ Neutron N1-16 computes a real convolution under ThyraOS, using
NXP's own Neutron runtime linked into a board image. This proves the
accelerator works on this OS and measures what the closed runtime costs,
which is the number to weigh a native driver against.

Verified on the FRDM-MCXN947, 2026-09-15. A 16-channel 8x8 INT8
convolution, converted by NXP's compiler, ran on the NPU and its output
matched the host CPU golden on 1015 of 1024 bytes; the nine that differ
are each off by one, the one-LSB gap between the hardware's INT8 rescale
rounding and TensorFlow's reference rounding, not an error.

```
neutronInit         -> 0
neutronModelPrepare -> 0
neutronRunBlocking  -> 0
1015/1024 bytes equal the host golden; the 9 others differ by 1
```

## What it took

Small, once the pieces were understood:

- **The runtime**, version-matched to the compiler, is in the SDK at
  `target/mcxn94x/mcxn/`: `libNeutronFirmware.a` (the operator kernels
  and the microcode interpreter) and `libNeutronDriver.a`. They are
  almost self-contained. Their only external symbols are `memcpy`,
  `memset` (the image already has these) and `printf`, `puts`,
  `snprintf`, which are stubbed because only error paths use them.
  `getNeutronRegisters` (the NPU base), the allocator, the cache hooks
  and the timer are all defined inside, so no board example was needed.
- **Hard-float archives, soft-float image.** The archives pass floats in
  VFP registers; this image is soft-float. The linker accepts the mix
  because the API passes only pointers and ints, and the block's own
  float math just needs the FPU turned on, which the image now does
  (CPACR CP10/CP11) before the first call.
- **The call sequence** mirrors NXP's TensorFlow-Lite-Micro kernel:
  `neutronInit`, then `neutronModelPrepare` with the compiler's
  microcode and weights, then `neutronRunBlocking` with input and output
  buffers. The microcode (264 bytes), weights (2432 bytes) and the
  golden output are extracted from the compiled model with the tooling
  in [tools/neutron](../../tools/neutron/README.md).

The whole ThyraOS side is about 200 lines of foreign-function glue in
`soc/mcxn947/core0/src/neutron.rs`, behind the `npu-nxp` feature. NXP's
binaries and the model blobs live in `soc/mcxn947/core0/npu-nxp/`, which
is gitignored: they are NXP's, not redistributed, and regenerated from a
local SDK copy.

- **The FPU's automatic state preservation is turned off** (FPCCR.ASPEN
  and LSPEN cleared) while the runtime runs, as a precaution: the
  kernel's context switch knows only the basic exception frame, and
  once the runtime's first VFP instruction sets CONTROL.FPCA, a tick
  during a run would push the extended frame. Nothing else on the
  board uses the FPU's registers, so nothing is lost.
- **On a multi-layer model the runtime runs once per reset, no more.**
  With the demo's five-operator model (2,880 bytes of scratch) its
  first run is right, but it leaves the caller's stack overwritten
  with activation bytes (the thread faults on its return with a PC of
  0x80808080 and the like), and a second run bus-faults inside
  `neutronFwInterpreter` whatever is renewed between the two: a fresh
  microcode copy, a cleared context and prepare, a full deinit and
  init. With its pointer tables in static memory instead of the stack
  it returns a wrong result instead of faulting. None of this happens
  with the one-layer convolution, which uses no scratch. Not chased
  further: the runtime is a closed binary and the driver it was the
  oracle for is proven (below). MEASURED, 16 September 2026.

## The cost to the OS

| image | flash | RAM |
| --- | --- | --- |
| base | 275 KiB | 135 KiB |
| with the NXP runtime | 321 KiB | 152 KiB |
| delta | +46 KiB | +17 KiB |

The +46 KiB of flash is the runtime, and most of it is the full set of
operator kernels; NXP ships a kernel-selection mechanism, so a
conv-only image should link roughly 10 to 15 KiB. The +17 KiB of RAM is
mostly this demo's generous buffers (about 19 KiB of microcode, weights,
scratch and context), which a real integration sizes to the model; the
runtime's own state is about 4 KiB. Turning the FPU on is the one change
that reaches beyond the feature, and it is otherwise harmless.

## The trade to weigh

Running the NPU today costs about 46 KiB of NXP binary and covers every
operator. A native ThyraOS driver would be one to two kilobytes, cover
only what we implement, and carry no closed code, but it needs the
physical register map that the sequencer dump does not give (see
[npu-register-recipe.md](npu-register-recipe.md)). This image is also
the oracle for that map: run it with the accelerator's window marked
no-access in the MPU and log where the runtime writes.

## The oracle run, done

`npunxp trace` runs the same convolution with the runtime's writes
trapped and logged by the arch's `mmio_trace` (the window read-only in
the MPU, each store decoded, emulated and stepped over). It gave the
physical register map, written up in
[npu-register-recipe.md](npu-register-recipe.md), and with it
`npunxp native` runs the layer through ThyraOS's own driver with no NXP
code on the board, producing the identical output. The runtime's cost
above is therefore a choice, not a necessity: the native driver is a
few hundred lines and the compiler's program and weights are data.

## The oracle for the demo model (2026-09-16)

`npunxp model <index>` (an image with both `npu-nxp` and `board-app`)
runs one of the demo's 64 held-out windows through NXP's runtime and
through ThyraOS's driver on the same block, one window per reset. Eight
windows sampled (0, 1, 2, 3, 5, 8, 13, 21): the two agree score for
score on all eight, and both differ from the host's int8 interpreter
by one to three steps in some scores, so that distance is the block's
own rounding across five layers, not the driver's. The plan's phase 2
records the numbers (`docs/plan-npu-demo.md`).

## Reproducing

Build and flash the feature image directly (the harness's plain `run`
does not pass the feature):

```sh
cargo build -p mcxn947-core0 --target thumbv8m.main-none-eabi \
  -F frdm-mcxn947 -F npu-nxp --release
probe-rs download --chip MCXN947 --speed 500 \
  target/thumbv8m.main-none-eabi/release/mcxn947-core0
```

Then `npunxp` at the shell runs the convolution and checks it.
