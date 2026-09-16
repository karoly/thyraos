# The NPU driver: what the accelerator is for

The MCX N947 carries an eIQ Neutron N1-16, a small neural-network
accelerator, and `npu.rs` beside this file drives it from ThyraOS with
no vendor code on the board. This page says what the block is good for
in practice, in the numbers this board gave, so that a reader deciding
whether to use it does not have to read the driver. How the driver was
built, and the register map it uses, are in
[docs/MCXN947/npu-register-recipe.md](../../../../docs/MCXN947/npu-register-recipe.md).

## What it changes

The block turns a small 8-bit neural network from something this
microcontroller cannot afford into something it can run continuously,
cheaply, while the core does other work.

The measurement behind that claim is one convolution layer of 294,912
multiply-accumulates (a 16-channel 8 by 8 image through 16 filters of 3
by 3), run both ways on the FRDM-MCXN947 (MEASURED, 2026-09-16):

| where | time | note |
| --- | --- | --- |
| the Cortex-M33 at 150 MHz, plain Rust | 54,500 us | operands in flash |
| the NPU, driven by this driver | 223 us | twelve jobs, programmed and polled by the core |
| the block's arithmetic bound | 122 us | 16 multiply-accumulates per cycle |

A twenty-layer model of that size is a second of core time per
inference, or about five milliseconds on the block. That is the
difference between one classification a second with the core saturated
and a hundred a second, or one a second with the core asleep for 99 %
of the time. The block is a bus master: the core writes a few dozen
registers per job and waits, so it is an accelerator in the same sense
a DMA controller is, and it fits the same place in a real-time design.

## What it is good for

The block computes 8-bit convolution, depthwise convolution, fully
connected layers, pooling, elementwise add and multiply, a few
activations and one form of LSTM, on models that fit in SRAM (the
operator list is chapter 20 of the MCX N reference manual, a vendor
assertion). That suits three kinds of work:

- **Classifying a sensor stream, always on.** Vibration or current
  signatures for machine anomaly detection, activity or gesture
  recognition from an inertial sensor, audio events or a keyword from a
  microphone. Small models, run constantly, within a battery or thermal
  budget where a busy core is unwelcome.
- **Tiny vision.** Presence of a person or a face on a low-resolution
  image, which is what the vendor's own demonstrations on this board do
  with a camera module. Presence and rough classification, not
  recognition.
- **Pre-filtering.** A cheap model on every sample, waking the expensive
  path (the core, the radio, a network round trip) only on a hit.

## What it is not

It runs no floating point and nothing outside that operator list, so
no transformer of any size and no model that does not fit the SRAM
(weights can stay in flash and be fetched ahead of each layer, at some
cost). Every job carries a fixed programming cost of roughly 150 cycles
(a vendor assertion from the compiler's target description), so very
small layers gain less than large ones; the gap between 223 us and the
122 us bound above is that cost, twelve times over. The compiler that
turns a model into the block's program is a closed host-side tool; only
its output reaches the board, and that output is data.

## What it means for this OS

With this driver the FRDM-MCXN947 can be a smart sensor node: a
loadable program owns a model and a data stream, submits the model's
layers to the block the way it would submit DMA transfers, and sleeps
between them. On this particular board the data would arrive over
Ethernet, from the SD card or from a camera on FlexIO, because the
board carries no microphone or accelerometer of its own.

The driver replays a compiled program of any length (`run_program`):
the demo in [docs/plan-npu-demo.md](../../../../docs/plan-npu-demo.md)
runs a five-operator network of 21 jobs this way, 4.6 ms per window
with the thread asleep between jobs (the block's completion interrupt,
line 97, enabled by bit 0 of the mode word), or 2.9 ms polling. NXP's
own runtime on the same block produces the same scores. A vibration
stream over Ethernet, classified here, shown on the LED.
