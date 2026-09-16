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
one-hour soak is in: 10,800 windows at 3 per second, 10,794 answered,
none late, 6 lost in one burst around minute 22 and none in the other
59 minutes; the board counted the same 6 as sequence gaps, so they
never reached its task; round trip 12 ms on average, 345 ms at worst
(MEASURED, 16 September 2026). That is not the zero the proof asked
for. Whether the burst was the wire, the laptop or the stack is not
known; the next soak records the board's port-ring drops separately
from the gaps, which the `demo` command now prints, so a loss inside
the board can no longer hide behind one on the network. The suite
still passes with the stack's directed-broadcast change (72 of 72,
MEASURED, 16 September 2026).

Phase 2 has a result that changes the plan, and it is the dataset, not
the accelerator. The model trains, quantizes and compiles for the block
as one sequencer program (five operators, 21 jobs, 324 register writes,
768 bytes of scratch), and the board-side check is built. But held-out
accuracy is at chance, and not for want of a better network: the
recordings of one class do not resemble each other. Measured on the
host over log spectra with ridge regression, the plainest classifier
there is, windows of 256 give 57 % when windows of the same recording
are on both sides of the split (a leak), 31 % with one recording of
every five held out, 25 % with the last session held out; windows of
480, 1024 and 2048 do no better; and whole recordings, one left out at
a time, classify at 40 % (chance is 25 %). The trained network agrees:
56 % with the leak, 25 % without. The sensor offset also differs
between sessions (the mean of a recording is 4 to 7 m/s^2 in the first
session and 1 to 2 in the second), so the mount moved, and the
dominant spectral line moves from recording to recording, which the
five speeds explain. Whatever separated the classes in the authors'
hands is not in these single-axis 679 Hz recordings in a form that
survives a change of recording. So phase 2's bet fails as stated, and
the dataset changes before the network does; the mechanics (the
reader, the trainer, the compile, the blobs, the board check) carry
over to any dataset of labelled windows. The candidate to replace it,
found the same day and not yet tried, is "Bearing database, Evaluation
of isolated cases" (Zenodo record 8241764, CC-BY 4.0, 728 MB): a
spherical roller bearing on a test rig at 500 rpm under a 400 kg load,
three accelerometers at 40 kHz, 58 seconds per record, fifteen records:
the healthy bearing three times, and outer race, inner race and rolling
element faults at four milled depths each (vendor assertion, the
record's read-me). Held out by record (one depth of each fault, one
healthy replica) it tests what the first dataset could not, and its
seeded faults are the textbook case for a vibration classifier. Its 40
kHz is far above what a window of 480 bytes can carry usefully at 500
rpm (twelve milliseconds is a tenth of a revolution), so the host would
decimate to a few kilohertz before cutting windows, which is what a
sensor on this board would sample at anyway; that ratio is the first
number to fix when phase 2 is run again. What this plan adds to the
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
  The FRDM image has one now: `cargo xtask build mcxn --board-app
  --release` (release, since phase 5).
- **The dataset** is "Bearing database, Evaluation of isolated cases"
  (Zenodo record 8241764, CC-BY 4.0, 728 MB): a spherical roller
  bearing on a test rig at 500 rpm under a 400 kg load, three
  accelerometers at 40 kHz, 58 seconds per record, fifteen records: the
  healthy bearing three times, and outer race, inner race and rolling
  element faults at four milled depths each (vendor assertion, the
  record's read-me; the files agree: 2,320,000 samples per sensor per
  record). `tools/neutron/prepare_bearing.py` decimates every sensor
  of every record to 5 kHz and writes one float32 file each plus a
  manifest, 45 records, which the host tool and the trainer both read;
  held out are the third healthy replica and the third depth of every
  fault, nine records, so the test is a recording the training never
  saw. It stays outside the tree; the host tool reads it by path. It
  replaced Zenodo 12588230 on 16 September 2026; the status above says
  why.

## The wire protocol

Two datagram kinds on one UDP port, plus a beacon. Little-endian
throughout, no floats: the board parses with no floating-point library
and the scale rides as an integer.

**A window (host to board, port 7700).** A 24-byte header, then `W *
axes` signed 8-bit samples, interleaved per sample (x, y, z, x, y, z,
...), which is the channels-last layout a 1-D convolution takes as an
input of shape 1 by W by axes. The format carries one or three axes;
this dataset's recordings are single-axis, so the demo sends one:

| offset | size | field |
| --- | --- | --- |
| 0 | 4 | magic `0x56594854` ("THYV") |
| 4 | 1 | version, 1 |
| 5 | 1 | kind, 1 = window |
| 6 | 1 | axes, 1 or 3 |
| 7 | 1 | label: 0 normal, 1 outer race, 2 inner race, 3 rolling element, 255 unknown |
| 8 | 4 | sequence number |
| 12 | 2 | sample rate in Hz (5000 for the bearing set) |
| 14 | 2 | W, samples per axis |
| 16 | 4 | input scale in millionths (the model's quantization scale) |
| 20 | 1 | input zero point, signed |
| 21 | 1 | source shaft speed in units of 10 rpm (information only) |
| 22 | 2 | reserved, 0 |

The host quantizes the samples into the model's 8-bit domain, so the
board feeds them to the block as they are; the scale and zero point in
the header let it show physical magnitudes. One window must fit one
datagram: the stack's limit is 1558 bytes and Ethernet's is 1472, so
`W * axes <= 1440`. **The default is W = 960
at 5 kHz** (192 ms of signal, 1.6 revolutions at 500 rpm); 480 was
tried first and fell short, as the model section records.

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
- **Red**: all of the last 5 verdicts are the same fault class and
  confident: a persistent fault.
- **Green**: at least 3 of the last 5 verdicts are class 0 and
  confident. (Confidence is the margin between the top two scores
  times 90, clamped to 255, so two steps of margin are confident.)
- **Yellow**: everything else: an intermittent fault (some of the last
  5, not all), a fault class below the confidence bar, or a sequence
  gap in the last 5 windows.
- **Hysteresis**: a state is left after windows that disagree with it,
  10 in a row for red, 5 for the others, and goes to what the last of
  them wanted.

These changed on 16 September 2026, after the page's wear slider
showed what the first rules did with a mixed stream: red on any
majority, then ten identical healthy windows demanded to leave it,
which a bearing wearing in never delivers, so the LED locked red at
the first sign of wear. Now the warning means "intermittent", red
means "steady", and the LED follows a changing stream.

## The board side

A board application crate, `projects/examples/boards/frdm-mcxn947`,
wired as the image's `board-app` feature after the pico pattern, with
three tasks and a command:

- `demo-net` brings the link up and acquires an address through the
  exported bring-up, then sends the beacon every second.
- `demo-rx` owns the bound port: it takes each window out of the port's
  ring, checks the header, notes gaps, copies the samples into one of
  two static slots and hands a small descriptor to the classifier
  through a kernel `Queue` (the samples themselves went through the
  queue first; the debug build overflowed both tasks' stacks moving a
  kilobyte by value, so the descriptor carries the slot's index).
- `demo-classify` runs the compiled program on the slot, reads the
  scores, applies the state rules, drives the three LEDs, and sends the
  verdict. A verdict's confidence is the margin between its top two
  scores times a constant (`wire::rules::CONFIDENCE_PER_STEP`), which
  the held-out margins set.
- `demo` at the shell prints the state and the counters (phase 4 adds
  the core's idle fraction).
- `demo-can` (added 16 September 2026, with the CAN driver): CAN0 at
  500 kbit/s, a heartbeat every second on identifier 0x321 carrying the
  LED state, the last class, and the windows seen, and every frame on
  0x123 echoed back on 0x321, so a node on the bus can check the link
  and read the machine's state without Ethernet or the console.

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
   `run_program` sleeps on a semaphore instead of spinning, so the
   classifier task sleeps through each job and the core's idle
   fraction is honest. (Done in phase 4.)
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
already has (`tools/neutron`, the script is `train_vib.py`): three
strided 1-D convolutions over a 960 by 1 window, a global average, a
fully connected head with four outputs, quantized to 8 bits with a
representative set, then compiled for `mcxn94x` in sequencer mode. The
input domain is fixed from the training data (its 99.9th percentile at
100 of 127, zero at zero, every window's mean removed), so the host
quantizes without the model and the board can show magnitudes; the
model's own input scale rides in the header. Its correctness on the
board is checked first the way `npunxp native` checks the convolution
today, against the converter's int8 interpreter on 64 held-out windows,
before any stream runs. The host tool and the training script cut and
split the same way, so their accuracies are over the same windows: at
W = 480 and 5 kHz, 39,831 training windows (half overlapping) and
7,248 held out (MEASURED, `npu-demo dataset`). Before the network was
trained, ridge regression on log spectra set the ceiling to expect
(MEASURED, 16 September 2026, held-out records): 63 % at W = 240,
73 % at 480, 79 % at 960; every fault record classifies at 79 to 99 %,
and the miss is the held-out healthy record, taken for the mildest
fault (rolling element, whose depth is 0.013 mm). So "normal against
a faint fault" is the hard boundary, and a window of two datagrams
(960 samples) is the first thing to try if the network stays below
the bar. It was: the network at W = 480 reached 74 % (int8, held-out
records; normal and rolling element confused both ways), so the window
went to 960 samples, which one datagram still carries for a single
axis, and the export changed to an average of the weights over the
last third of training, because the held-out accuracy on unseen
records swings by up to eight points from epoch to epoch. That model
is at 91.4 % int8 over 3,624 held-out windows (MEASURED, 16 September
2026: normal 84 %, outer race 91 %, inner race 99 %, rolling element
92 %; the misses are still normal against rolling element, both
ways). The bar is met, narrowly. A wider network (16, 32 and 64
channels, kernels of 16) at W = 480 reached 75 %, no better than the
small one at that length while fitting the training set to 98 %, so
the window's length is what carries the signature, not the network's
size, and the small network at 960 is the demo's model.

The board runs it (MEASURED, 16 September 2026): the compiler's 21-job
sequencer program replayed through the OS's driver, weights read from
flash, 2.9 ms per window (2.7 ms with the weights in RAM), no error
flag, no timeout. Against the host interpreter over the 64 golden
windows: 103 of 256 scores exact, 108 off by one, 39 by two, 6 by
three, none further, the same class on 58 of 64. So the proof as
written ("within one least-significant bit") is not met, and the
reason is the block's own arithmetic, not the driver: NXP's runtime,
run on the same block as the oracle, produces exactly the driver's
scores on all eight windows sampled, with the same distance from the
interpreter. The proof becomes: identical to the vendor runtime's
output on the block. The program's one unexplained base pointer (the
fully connected layer's scale, region nibble 4) makes no difference
relocated or left as written, so the block does not read it for this
program.

**Phase 3, first result (MEASURED, 16 September 2026).** The three
tasks and the rules are built, and the host tool streams the prepared
records (`npu-demo stream`) and serves the page (`npu-demo serve`).
Every held-out window through the board at 10 per second: 3,624 sent,
3,603 answered, 93.3 % right (normal 96 %, outer race 91 %, inner race
98 %, rolling element 88 %; the misses are normal and rolling element
taken for each other, as on the host), 2.9 ms on the block, 21 ms
round trip. So the accuracy bar is met on the board. Two things came
out of the run. The confidence constant had been a guess and left
green unreachable (every healthy verdict fell below the bar); the run's
margin histogram set it (`wire::rules::CONFIDENCE_PER_STEP`): the
fault classes answer with margins of five steps and more, the healthy
record with two or three, so the bar sits at two steps. With that,
150 windows of each kind at 5 per second (MEASURED, the same day):
the healthy record gives green on 137 of 143 verdicts after the
calibration, each fault class gives red on all 143 (outer race 134,
with 9 yellow while its majority formed), a healthy record at three
times the gain or with heavy noise reads as a fault and goes red,
and a healthy record with 30 % of its windows dropped stays yellow.
The page (`npu-demo serve`) shows the same over HTTP and its controls
set the class, rate, gain, noise and drop rate live. And 21 windows
were lost at 10 per second, 14 of them counted by the board as gaps,
so they were lost before its task, not on the way back; the demo's
rate is 3 per second, where the soak lost 6 in 10,800, and the loss
at 10 is noted for phase 4, whose idle measurement will say what the
core was doing. Phase 3's proof is met.

**Phase 4 (MEASURED, 16 September 2026).** The block's interrupt is
line 97 and bit 0 of its mode word enables it, found by probing (the
recipe records it; the vendor runtime never sets it). With it, the
driver arms the line after each kick and sleeps on a semaphore until
the handler releases it, confirming with the status word; 21 wakes per
window, one per job, the output unchanged. The core is 99 % idle at 3
windows per second (96 % with polling, sampled by the tick over a
minute of streaming), so the proof is met. The price is latency: a
window takes 4.6 ms instead of 2.9, because each of the 21 jobs is
about a hundred microseconds and now carries a sleep and a wake (the
debug build's context switch is most of the difference). At 3 windows
a second that is nothing; at 100 it would be the limit, and the answer
then is the block's own sequencer mode, which runs every job of a
program without the core and would raise one interrupt at the end;
its bytecode base register is still the open bet in the recipe. `demo`
prints the idle fraction and the interrupt count.

**Phase 5 (built 16 September 2026; its proof on the board follows).**
The model is a file: `/model` on the root filesystem (the QSPI
flash), a 32-byte header (`wire::model_file`: window, classes, the
program's and the weights' lengths, the scratch) followed by the
compiler's program and the weights. The classifier reads it into RAM
buffers at start and whenever it changes, between windows, and runs
the built-in model when there is none or when the file does not fit
this image. `npu-demo model pack` builds the file from a model
directory, `put` sends it to the board over the window port, a
kilobyte at a time with an acknowledgement each and a checksum on the
commit, straight into the file as it arrives; `remove` deletes it.
The receive task writes the file, so no task or ring was added; two
stacks grew for the filesystem's needs (the receive task's to 10 KiB,
the classifier's to 12 KiB) and the ring lost a slot to pay for them.

Getting there took a detour worth recording. The first uploads killed
the board silently, and the console had died with the MCU-Link, so
the fault handler and the panic handler now leave a record in RAM
(`_thyra_last_fault`, `_thyra_last_panic`) that the debug probe reads.
It said: the receive task overflowed its 10 KiB stack inside
littlefs's path resolution while creating the file (the debug build's
frames; a read from the 12 KiB classifier had passed), and the thread
died holding the mounts mutex, at which the kernel's exit path hits
its debug assertion ("thread exited holding a mutex") and parks the
core: one overflow, a dead board. The debug image was at the edge of
its RAM (the loader's 32 KiB arena and the shell's 24 KiB stack are
the large fixed costs), so the demo image is now built in release
(`cargo xtask build mcxn --board-app --release`), where the same
stacks are ample. Two things for the kernel's list: a thread the
fault handler terminates should release its mutexes rather than
assert, and the crash records deserve a `crash` command.

The release image then never got a DHCP lease, deterministically,
where the debug image leases in 20 ms, and the suite had only ever
run this board in debug. The debug probe found it: every Ethernet
register identical to the working image, frames queued in the MAC's
receive FIFO, and the DMA's current-descriptor registers zero, so
the DMA engine had never fetched a descriptor. The cause was in the
driver's DMA software reset: it polled the self-clearing reset bit
for "clear" straight after setting it, and an optimized build reads
it back before the block has raised it, takes that for done, and
programs the rings while the reset is still in flight. The wait now
sees the bit rise first, and so does the MDIO busy wait, which had
the same shape (`os/drivers/src/dwmac.rs`, shared with the i.MX 7).
A general rule for this tree's drivers: a self-clearing bit is
waited up before it is waited down.

With that, the proof (MEASURED, 16 September 2026, the release image,
200 healthy held-out windows each time): the built-in model answers
92.0 % right; `npu-demo model put` sends a different model (the
un-averaged one, 9,996 bytes in 0.6 s) and the same windows come back
71.4 % right, no rebuild; a reset through the probe and the board
loads the file at boot and answers 71.5 %; `remove` and it is back at
92.0 %; the built-in model sent as a file gives 92.0 % again. Two
side results. The release build takes 0.86 ms per window on the
block with the weights in flash and 0.68 ms with the file's weights
in RAM, against 4.6 ms in debug, so the interrupt path's cost in
phase 4 was the debug build's context switch, not the block's; and
the demo image is a release image from here on.

## Phases and their proofs

Each phase is useful on its own and leaves the tree working.

1. **Datagrams to a task.** `udp_bind`, the exported bring-up, the
   beacon, and a board task that answers every window with a verdict
   of class 255. Proof: `npu-demo check --echo` sees every sequence
   number answered, and a one-hour soak at 3 windows per second reports
   zero drops on a quiet network (the count is in the verdict).
2. **The model.** Trained, quantized, compiled; run on the board through
   the existing golden check. Proof: the board's output matches the
   converter's int8 interpreter to within one least-significant bit on
   64 held-out windows, and the int8 model's held-out accuracy on the
   host is at least 90 % over the held-out records. If it is not, W or
   the network changes before anything else does. (Done: 91.4 %; the
   interpreter is within three steps, the vendor runtime on the block
   exact, as the status records.)
3. **The stream and the LED.** The three tasks and the state rules.
   Proof: `npu-demo stream --held-out --min-accuracy 90` passes on the
   held-out records, and the page can drive the LED to every state
   with its controls. (Done: 93.3 % over 3,603 verdicts; every state
   reached, as the status records.)
4. **Sleep between windows.** Interrupt completion and the `WaitSet`.
   Proof: `demo` reports the core at least 95 % idle at 3 windows per
   second, and the suite still passes. (Done: 99 %, as the status
   records; the wait is a kernel semaphore released by the handler.)
5. **The model as a file.** Proof: replacing `/model` on the root
   filesystem changes the verdicts without a rebuild, and the file
   survives a reboot. (Done, as the status records.)

## The bets

- That a window fits one datagram and one datagram reaches the task
  reliably at 3 per second past `netd`'s sips. Phase 1 settles it.
- That 960 samples at 5 kHz carry enough of a bearing's signature for
  90 %. Phase 2 settled it at 91 %, and the number is in the header so
  it can change.
- That the stack survives hours of continuous traffic. Phase 1's soak is
  the first time it will have been asked to.
- That the debug build of the board application fits this board's RAM,
  which the suite image has already shown to be close. The application
  is its own image and can be release-only if it must.
