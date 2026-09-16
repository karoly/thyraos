# Plan: the NPU demo, a machine listening to a vibration stream

One host tool streams recorded accelerometer windows to the FRDM-MCXN947
over Ethernet; the board classifies each window on its neural
accelerator and shows the machine's state on its RGB LED: blue while
calibrating, green when all is well, yellow for a warning, red for a
fault. The board answers every window with its verdict, so the same
tool is the demo's web page and its test harness. Every fact below was
read from the tree and carries its citation, in the spirit of
[writing-style.md](writing-style.md); every number that will judge a
result is fixed here, before the result exists.

**Status, 16 September 2026.** Phase 1 is built and its first proof is
in: a task on the board binds the window port, and the host's echo
check streamed 300 windows at 3 per second and got all 300 verdicts
back, none lost, none late, no gaps, 13 ms round trip on average (the
receiving task gets its datagrams through `netd`'s 20 ms sips, which is
that latency). The board sends its beacon (its counter says so, none failing),
but this laptop hears neither the beacon nor the reply to a broadcast
probe: its default route is a VPN tunnel, which swallows a limited
broadcast on the way out, and its firewall drops what has no outbound
flow to match, which a reply to a broadcast is. Two things followed. The
stack now accepts the subnet-directed broadcast as well as the limited
one (it reached the board, and the board answered). And `npu-demo
discover` sweeps each interface's network with unicast probes, whose
replies the firewall passes; that found the board in four seconds. The
one-hour soak is running as this is written. What this plan adds to the
operating system is listed in its own section, because that is the
reason to build the demo.

## What the demo is for

It exercises, end to end, the path a real product on this board would
use: data in over the network, a model on the accelerator, a decision
acted on locally, and a readable answer sent back. Each piece that is
missing today is a general capability, not demo scaffolding: a way for a
task to receive datagrams, the accelerator signalling completion by
interrupt, a model kept as a file. The demo is the proof that they work
together, and the soak test that finds what the suite's short runs
cannot.

## What exists

- **The stack hands each received packet to whoever polled, and keeps
  nothing.** `Netif::poll` pulls one frame and returns UDP or TCP
  addressed to us as a `Pkt` (protocol, source address and port,
  destination port, payload offset and length); "a packet nobody waits
  for is simply dropped by ignoring the return value: this stack has no
  queues" (`os/net/src/lib.rs:250-254`). The whole interface is one
  mutex, `NET`; commands hold it for their entire exchange and the
  `netd` task takes it in short sips, draining up to eight packets
  every 20 ms and dropping them on the floor
  (`os/platform/src/net.rs:11-14`, `netd_main`). So a task that wants
  datagrams cannot simply poll: `netd` would eat half its stream. That
  is the first thing to build.
- **Sending is there.** `send_udp(dst, dst_port, src_port, payload)`
  takes a payload up to `TX_LEN - 42` = 1558 bytes; the receive scratch
  is `RX_LEN` = 1600 bytes, a full frame (`os/net/src/lib.rs:27-28,
  464-465`).
- **Bring-up is a shell command.** `net eth` runs `net_up_on`, which is
  private (`os/platform/src/net.rs:792`); a task needs it exported.
- **The LEDs are three separate lines**: RED on P0.10, GREEN on P0.27,
  BLUE on P1.2, all active-low, taken by silkscreen index through
  `take_led` and driven with `on`, `off`, `toggle`
  (`bsp/frdm-mcxn947/board.dts:87-91`, `bsp/devices`). Yellow is red
  and green together.
- **The accelerator runs a compiled program.**
  `thyra_drivers::mcxn::npu::run_program` replays the compiler's
  sequencer program with the pointer regions relocated into buffers the
  caller owns, polling the status word after each job; 223 us for a
  294,912-MAC convolution (MEASURED, `docs/MCXN947/npu-register-recipe.md`).
- **A board application is an image feature.** The pico showcase is a
  library crate with `#[task]`s and `default_app!("shell", ...)`,
  selected by the image's `board-app` feature and built with
  `cargo xtask run pico --board-app`
  (`projects/examples/boards/pico`, `soc/imx7d/a7/Cargo.toml:33-34`).
  The FRDM image has no such feature yet.
- **The dataset** is "Vibration based Fault Diagnosis of Machines"
  (Zenodo record 12588230, CC-BY 4.0): a tri-axial accelerometer at 679
  samples per second per axis, four machine states (normal, cracking,
  offset pulley, wear) at five speeds from 1262 to 1424 rpm, 90 MB
  zipped (vendor assertion, the record page). It stays outside the
  tree; the host tool reads it by path.

## The wire protocol

Two datagram kinds on one UDP port, plus a beacon. Little-endian
throughout, no floats: the board parses with no floating-point library
and the scale rides as an integer.

**A window (host to board, port 7700).** A 24-byte header, then `W *
3` signed 8-bit samples, interleaved per sample (x, y, z, x, y, z, ...),
which is the channels-last layout a 1-D convolution takes as an input of
shape 1 by W by 3:

| offset | size | field |
| --- | --- | --- |
| 0 | 4 | magic `0x56594854` ("THYV") |
| 4 | 1 | version, 1 |
| 5 | 1 | kind, 1 = window |
| 6 | 1 | axes, 3 |
| 7 | 1 | label: 0 normal, 1 cracking, 2 offset pulley, 3 wear, 255 unknown |
| 8 | 4 | sequence number |
| 12 | 2 | sample rate in Hz, 679 |
| 14 | 2 | W, samples per axis |
| 16 | 4 | input scale in millionths (the model's quantization scale) |
| 20 | 1 | input zero point, signed |
| 21 | 1 | source speed, in units of 10 rpm above 1000 (information only) |
| 22 | 2 | reserved, 0 |

The host quantizes the samples into the model's 8-bit domain, so the
board feeds them to the block as they are; the scale and zero point in
the header let it show physical magnitudes. One window must fit one
datagram: the stack's limit is 1558 bytes and Ethernet's is 1472, so
`W <= 480`. **The default is W = 256** (0.38 s of signal); whether the
model is accurate at that length is the first bet training settles.

**A verdict (board to host, to the window's source port):**

| offset | size | field |
| --- | --- | --- |
| 0 | 8 | magic, version, kind = 2, reserved |
| 8 | 4 | the window's sequence number |
| 12 | 1 | class, as above |
| 13 | 1 | confidence, 0 to 255 |
| 14 | 1 | LED state: 0 blue, 1 green, 2 yellow, 3 red |
| 15 | 1 | flags: bit 0 a sequence gap was seen, bit 1 still calibrating |
| 16 | 4 | microseconds the accelerator took |
| 20 | 4 | windows seen since start |
| 24 | 4 | windows dropped (gaps) since start |
| 28 | 8 | the four class scores, signed 16-bit each |

**A beacon (board to broadcast, port 7702, once a second):** magic,
kind = 3, the board's address, its LED state, uptime in seconds,
windows seen and dropped. It is how the host finds the board after
DHCP without being told an address, and how the web page shows a
heartbeat when no stream runs.

## The state rules

The LED follows rules over verdicts, not the last verdict, so it does
not flicker and so a "warning" exists although the dataset has no such
class. The numbers are fixed here:

- **Blue, calibrating**: until 8 windows have been classified since the
  stream began or since a gap of more than 5 seconds.
- **A verdict is "confident"** when its confidence is at least 180 of
  255.
- **Green**: the majority of the last 5 verdicts is class 0 and
  confident.
- **Red**: the majority of the last 5 verdicts is one fault class and
  confident, for 5 windows in a row.
- **Yellow**: everything else: a fault class below the confidence bar,
  a split majority, or a sequence gap in the last 5 windows.
- **Hysteresis**: leaving red for green needs 10 consecutive green
  windows; every other change needs 5.

## The board side

A board application crate, `projects/examples/boards/frdm-mcxn947`,
wired as the image's `board-app` feature after the pico pattern, with
three tasks and a command:

- `demo-net` brings the link up and acquires an address through the
  exported bring-up, then sends the beacon every second.
- `demo-rx` owns the bound port: it takes each window out of the port's
  ring, checks the header, notes gaps, and hands the sample block to
  the classifier through a kernel `Queue`.
- `demo-classify` copies the samples into the accelerator's input
  buffer, runs the compiled program, reads the scores, applies the
  state rules, drives the three LEDs, and sends the verdict.
- `demo` at the shell prints the state, the counters and the core's
  idle fraction.

In the first version the compiled program and weights are embedded in
the image, as `npunxp` embeds them today; the fourth phase moves them to
a file on the root filesystem.

## What the operating system gains, in order

1. **A task can receive datagrams.** `udp_bind(port, ring)` in the
   platform's network layer: the caller lends a ring buffer (the same
   pattern as the MMIO trace's lent log, so an image that never binds
   pays nothing), `netd` and every other poller dispatch a matching UDP
   packet into it instead of dropping it, and `recv(timeout)` parks the
   task on a kernel primitive. This is the seed of a socket interface,
   and phase 1 is its proof.
2. **Bring-up as a function**, `net::up(Want)`, for tasks.
3. **The accelerator signals completion by interrupt** (line 97) and
   `run_program` waits on a `WaitSet` instead of spinning, so the
   classifier task sleeps for the 223 us and the core's idle fraction
   is honest.
4. **A model is a file**: the program and weights read from the root
   filesystem at start, so a new model is a copy, not a build.
5. Later, and not in this plan: the same three things exported through
   the program ABI, so a loadable program can do what this task does.

## The host tool

`tools/npu-demo`, one Rust binary with no web framework: it reads the
dataset directory, cuts windows, quantizes them with the model's scale,
streams them at a chosen rate, listens for verdicts and beacons, and
serves one embedded page over plain HTTP that draws the stream, the
label, the board's answer, the LED colour, and a running accuracy. The
page's controls exist to make every LED state reachable on demand: gain,
added noise, a dropped-window rate, the class and speed subsets, and the
rate. A headless mode, `npu-demo check`, streams a held-out set, counts
verdicts against labels, and exits non-zero below the accuracy bar in
the next section; that is the demo as a test in the harness.

## The model

Trained on the host in the TensorFlow container the Neutron toolchain
already has (`tools/neutron`): a few 1-D convolutions over a 256 by 3
window, pooling, a fully connected head with four outputs, quantized to
8 bits with a representative set, then compiled for `mcxn94x` in
sequencer mode. Its correctness on the board is checked first the way
`npunxp native` checks the convolution today, against the compiler's
own CPU reference, before any stream runs. Held-out windows come from
speeds and files the training never saw.

## Phases and their proofs

Each phase is useful on its own and leaves the tree working.

1. **Datagrams to a task.** `udp_bind`, the exported bring-up, the
   beacon, and a board task that answers every window with a verdict
   of class 255. Proof: `npu-demo check --echo` sees every sequence
   number answered, and a one-hour soak at 3 windows per second reports
   zero drops on a quiet network (the count is in the verdict).
2. **The model.** Trained, quantized, compiled; run on the board through
   the existing golden check. Proof: the board's output matches the
   compiler's CPU reference to within one least-significant bit on 64
   held-out windows, and held-out accuracy on the host is at least
   90 % across all five speeds. If it is not, W or the network changes
   before anything else does.
3. **The stream and the LED.** The three tasks and the state rules.
   Proof: `npu-demo check` reports at least 90 % accuracy on held-out
   windows at all five speeds, and the page can drive the LED to every
   state with its controls.
4. **Sleep between windows.** Interrupt completion and the `WaitSet`.
   Proof: `demo` reports the core at least 95 % idle at 3 windows per
   second, and the suite still passes.
5. **The model as a file.** Proof: replacing `/model` on the root
   filesystem changes the verdicts without a rebuild.

## The bets

- That a window fits one datagram and one datagram reaches the task
  reliably at 3 per second past `netd`'s sips. Phase 1 settles it.
- That 256 samples carry enough of a bearing's signature for 90 %.
  Phase 2 settles it, and the number is in the header so it can change.
- That the stack survives hours of continuous traffic. Phase 1's soak is
  the first time it will have been asked to.
- That the debug build of the board application fits this board's RAM,
  which the suite image has already shown to be close. The application
  is its own image and can be release-only if it must.
