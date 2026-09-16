//! The FRDM-MCXN947 board application: the NPU demo's board side.
//!
//! A host tool (`tools/npu-demo`) streams accelerometer windows to
//! this board over Ethernet; the board classifies each on the eIQ
//! Neutron accelerator, shows the machine's state on the RGB LED and
//! answers every window with a verdict, so the host is both the demo's
//! page and its test. The plan, the wire format and the numbers that
//! judge each phase are in `docs/plan-npu-demo.md`.
//!
//! The image is built in release (`cargo xtask build mcxn --board-app
//! --release`): the debug build's frames overflowed these stacks in the
//! filesystem paths, and the image sits at the edge of the RAM the
//! linker gives this core; the stacks below are release sizes.
//!
//! Three tasks. `demo-net` brings the link up and sends a beacon once
//! a second. `demo-rx` owns the window port: it checks each window's
//! header, notes sequence gaps, and hands the samples to `demo-classify`
//! through a kernel queue, so the port is drained while the block runs.
//! `demo-classify` runs the model on the accelerator (`model.rs`),
//! applies the LED rules (`wire::rules`), drives the three LEDs and
//! answers the window's sender with the verdict. A model can arrive
//! over the same port into `/model` (`wire::model_file`; `demo-rx`
//! writes it), and the classifier loads it between windows, so a new
//! model is a copy, not a build.

#![no_std]

pub mod model;

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use board_current as board;
use thyra_kernel::prelude::*;
use thyra_npu_demo_wire as wire;
use thyra_kernel::queue::Queue;
use thyra_platform::net;
use wire::rules;

// The demo leaves you at the shell; the board app registers it as the
// image's default app, like the pico showcase does.
thyra_kernel::default_app!("shell", thyra_shell::spawn_hook);

/// The image's entry: every registered `#[task]`, the platform's and
/// this app's.
pub fn spawn_all(core: CoreId, cluster: ClusterId) {
    thyra_kernel::task::spawn_registered(core, cluster);
}

/// The ring the bound port delivers into: three full-size datagrams
/// (windows and model uploads share the port; the uploader waits for
/// each acknowledgement, so it never holds more than one).
static mut RX_RING: [u8; 3 * net::UDP_SLOT] = [0; 3 * net::UDP_SLOT];
/// Set when `/model` changed; the classifier reloads between windows.
static RELOAD: AtomicBool = AtomicBool::new(false);
/// Upload datagrams taken, and where the upload path is (a debugger
/// reads it when the console is gone): 0 idle, 1 creating, 2 writing,
/// 3 finishing, 4 verifying, 5 removing, 9 done.
static UPLOADS: AtomicU32 = AtomicU32::new(0);
static UPLOAD_STEP: AtomicU32 = AtomicU32::new(0);
static FILE_LOADS: AtomicU32 = AtomicU32::new(0);

static SEEN: AtomicU32 = AtomicU32::new(0);
static ANSWERED: AtomicU32 = AtomicU32::new(0);
static GAPS: AtomicU32 = AtomicU32::new(0);
static BAD: AtomicU32 = AtomicU32::new(0);
static LAST_SEQ: AtomicU32 = AtomicU32::new(u32::MAX);
/// Datagrams the bound port had to drop because the ring was full.
static RING_DROPPED: AtomicU32 = AtomicU32::new(0);
/// Windows the classifier's queue had no room for.
static QUEUE_FULL: AtomicU32 = AtomicU32::new(0);
/// Windows the block refused (error flag or timeout).
static BLOCK_FAILED: AtomicU32 = AtomicU32::new(0);
static BEACONS_SENT: AtomicU32 = AtomicU32::new(0);
static BEACONS_FAILED: AtomicU32 = AtomicU32::new(0);
/// The LED state the board is in, as the wire names it.
static LED: AtomicU32 = AtomicU32::new(wire::LED_BLUE as u32);
/// The last verdict's class and the block's time for it.
static LAST_CLASS: AtomicU32 = AtomicU32::new(wire::CLASS_UNKNOWN as u32);
static LAST_US: AtomicU32 = AtomicU32::new(0);
/// Verdicts per class since start.
static PER_CLASS: [AtomicU32; 4] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];

/// One window on its way from the port to the classifier: a small
/// descriptor through the queue, the samples in a static slot, so no
/// task carries a kilobyte on its stack (the debug build overflowed
/// two stacks moving it by value).
#[derive(Clone, Copy)]
struct Job {
    seq: u32,
    src_ip: [u8; 4],
    src_port: u16,
    gap: bool,
    slot: u8,
}

/// Two windows deep: the block takes 3 ms and windows come at 3 to 10
/// a second, so one in flight and one waiting is plenty.
const SLOTS: usize = 2;
static JOBS: Queue<Job, SLOTS> = Queue::new();
static mut SLOT_SAMPLES: [[u8; model::WINDOW]; SLOTS] = [[0; model::WINDOW]; SLOTS];
static SLOT_BUSY: [AtomicBool; SLOTS] = [AtomicBool::new(false), AtomicBool::new(false)];

#[task(name = "demo-net", prio = 3, stack = 4096, on = Placement::core(0))]
fn demo_net(_: usize) {
    // Let the boot banner and the platform's bring-up land first, then
    // bring the link up, and keep trying: a cable plugged in later, or
    // a lease that did not come the first time, should not need a hand.
    sleep_ms(1500);
    let mut attempt = 0u32;
    while let Err(e) = net::up(net::Want::Wired) {
        attempt += 1;
        if attempt <= 3 {
            kprintln!("demo: network attempt {attempt}: {e}; trying again in 5 s");
        }
        sleep_ms(5000);
    }
    if attempt > 0 {
        kprintln!("demo: network up after {} attempts", attempt + 1);
    }
    let mut buf = [0u8; wire::BEACON_LEN];
    loop {
        sleep_ms(1000);
        let Some(ip) = net::ip() else { continue };
        let b = wire::Beacon {
            ip,
            led: LED.load(Ordering::Relaxed) as u8,
            uptime_s: timer::ticks() / timer::TICK_HZ as u32,
            seen: SEEN.load(Ordering::Relaxed),
            dropped: GAPS.load(Ordering::Relaxed),
        };
        if let Some(n) = b.encode(&mut buf) {
            if net::udp_send([255, 255, 255, 255], wire::PORT_BEACON, wire::PORT_BEACON, &buf[..n]) {
                BEACONS_SENT.fetch_add(1, Ordering::Relaxed);
            } else {
                BEACONS_FAILED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// A model upload in progress: the file's writer and the next offset.
/// Static, not on the receive task's stack: a littlefs writer carries
/// a cluster of cache.
static mut UPLOAD: Upload = Upload::new();

struct Upload {
    writer: Option<thyra_platform::mounts::Writer>,
    expected: u32,
}

impl Upload {
    const fn new() -> Self {
        Upload { writer: None, expected: 0 }
    }

    /// One upload datagram: write, commit or remove; returns the status
    /// to acknowledge with.
    fn take(&mut self, u: &wire::model_file::Upload, body: &[u8]) -> u8 {
        use thyra_platform::mounts::with_volume;
        use wire::model_file as mf;
        UPLOADS.fetch_add(1, Ordering::Relaxed);
        let status = match u.kind {
            mf::KIND_CHUNK => {
                if u.offset == 0 {
                    // A new upload: a fresh file, whatever came before.
                    UPLOAD_STEP.store(1, Ordering::Relaxed);
                    self.writer = with_volume("/model", |vol, inner| vol.create(inner).ok()).ok().flatten();
                    self.expected = 0;
                }
                if u.offset != self.expected {
                    return mf::ERR_ORDER;
                }
                UPLOAD_STEP.store(2, Ordering::Relaxed);
                match self.writer.as_mut() {
                    Some(w) => match with_volume("/model", |vol, _| w.write(vol, body)) {
                        Ok(Ok(())) => {
                            self.expected += body.len() as u32;
                            mf::OK
                        }
                        _ => mf::ERR_WRITE,
                    },
                    None => mf::ERR_WRITE,
                }
            }
            mf::KIND_COMMIT => match self.writer.take() {
                Some(w) if self.expected == u.total => {
                    UPLOAD_STEP.store(3, Ordering::Relaxed);
                    let finished = with_volume("/model", |vol, _| w.finish(vol));
                    UPLOAD_STEP.store(4, Ordering::Relaxed);
                    // Read it back: length and checksum as the sender computed them.
                    let (mut len, mut sum) = (0u32, 0u32);
                    let verified = matches!(finished, Ok(Ok(_)))
                        && with_volume("/model", |vol, inner| {
                            vol.read_with(inner, |chunk| {
                                len += chunk.len() as u32;
                                sum = chunk.iter().fold(sum, |a, &b| a.wrapping_mul(31).wrapping_add(b as u32));
                                true
                            })
                        })
                        .map(|r| r.is_ok())
                        .unwrap_or(false);
                    if verified && len == u.total && sum == u.sum {
                        RELOAD.store(true, Ordering::Release);
                        mf::OK
                    } else if !verified {
                        mf::ERR_WRITE
                    } else {
                        mf::ERR_SUM
                    }
                }
                Some(_) => mf::ERR_ORDER,
                None => mf::ERR_BAD,
            },
            mf::KIND_REMOVE => {
                self.writer = None;
                UPLOAD_STEP.store(5, Ordering::Relaxed);
                let _ = with_volume("/model", |vol, inner| vol.remove(inner));
                RELOAD.store(true, Ordering::Release);
                mf::OK
            }
            _ => mf::ERR_BAD,
        };
        UPLOAD_STEP.store(9, Ordering::Relaxed);
        status
    }
}

#[task(name = "demo-rx", prio = 2, stack = 8192, on = Placement::core(0))]
fn demo_rx(_: usize) {
    // SAFETY: this task is the ring's only user; the port keeps it forever.
    let ring = unsafe { &mut *core::ptr::addr_of_mut!(RX_RING) };
    let port = match net::udp_bind(wire::PORT_WINDOW, ring) {
        Ok(p) => p,
        Err(e) => return kprintln!("demo: {e}"),
    };
    // The datagram buffer and the upload state are static, not on
    // this task's stack: the filesystem path below the upload needs the
    // stack (the debug build overflowed 10 KiB creating the file).
    static mut RX_BUF: [u8; net::UDP_SLOT - 8] = [0; net::UDP_SLOT - 8];
    // SAFETY: this task is the only user of both.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(RX_BUF) };
    let upload = unsafe { &mut *core::ptr::addr_of_mut!(UPLOAD) };
    loop {
        let Some(d) = port.recv(buf, 500) else { continue };
        RING_DROPPED.store(port.dropped.load(Ordering::Relaxed), Ordering::Relaxed);
        if let Some((u, body)) = wire::model_file::Upload::decode(&buf[..d.len]) {
            let status = upload.take(&u, body);
            let mut ack = [0u8; wire::model_file::ACK_LEN];
            if let Some(n) = (wire::model_file::Ack { status, expected: upload.expected }).encode(&mut ack) {
                net::udp_send(d.src_ip, d.src_port, wire::PORT_WINDOW, &ack[..n]);
            }
            continue;
        }
        let Some((w, samples)) = wire::Window::decode(&buf[..d.len]) else {
            BAD.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        SEEN.fetch_add(1, Ordering::Relaxed);
        let last = LAST_SEQ.swap(w.seq, Ordering::Relaxed);
        let gap = last != u32::MAX && w.seq != last.wrapping_add(1);
        if gap {
            GAPS.fetch_add(1, Ordering::Relaxed);
        }
        // A window the model cannot take (another axis count or length)
        // is answered as unknown, so the sender sees the mismatch.
        if w.axes != 1 || w.samples as usize != model::WINDOW {
            BAD.fetch_add(1, Ordering::Relaxed);
            answer(w.seq, d.src_ip, d.src_port, wire::CLASS_UNKNOWN, 0, gap, 0, [0; 4]);
            continue;
        }
        let Some(slot) = (0..SLOTS).find(|&k| SLOT_BUSY[k].compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed).is_ok()) else {
            QUEUE_FULL.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        // SAFETY: the slot is marked busy above and released by the
        // classifier only after it has read it.
        unsafe { (*core::ptr::addr_of_mut!(SLOT_SAMPLES))[slot].copy_from_slice(samples) };
        let job = Job { seq: w.seq, src_ip: d.src_ip, src_port: d.src_port, gap, slot: slot as u8 };
        if JOBS.try_send(job).is_err() {
            SLOT_BUSY[slot].store(false, Ordering::Release);
            QUEUE_FULL.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Send one verdict back to the window's sender.
#[allow(clippy::too_many_arguments)]
fn answer(seq: u32, ip: [u8; 4], port: u16, class: u8, confidence: u8, gap: bool, npu_us: u32, scores: [i8; 4]) {
    let mut flags = 0;
    if gap {
        flags |= wire::FLAG_GAP;
    }
    if LED.load(Ordering::Relaxed) as u8 == wire::LED_BLUE {
        flags |= wire::FLAG_CALIBRATING;
    }
    let v = wire::Verdict {
        seq,
        class,
        confidence,
        led: LED.load(Ordering::Relaxed) as u8,
        flags,
        npu_us,
        seen: SEEN.load(Ordering::Relaxed),
        dropped: GAPS.load(Ordering::Relaxed) + RING_DROPPED.load(Ordering::Relaxed) + QUEUE_FULL.load(Ordering::Relaxed),
        scores: [scores[0] as i16, scores[1] as i16, scores[2] as i16, scores[3] as i16],
    };
    let mut out = [0u8; wire::VERDICT_LEN];
    if let Some(n) = v.encode(&mut out) {
        if net::udp_send(ip, port, wire::PORT_WINDOW, &out[..n]) {
            ANSWERED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The three LEDs as one state: blue, green, yellow (red and green
/// together) or red, all active-low lines behind `on` and `off`.
struct Leds {
    red: Option<board::Led>,
    green: Option<board::Led>,
    blue: Option<board::Led>,
}

impl Leds {
    fn take() -> Self {
        Leds { red: board::take_led(0), green: board::take_led(1), blue: board::take_led(2) }
    }

    fn show(&mut self, led: u8) {
        let (r, g, b) = match led {
            wire::LED_GREEN => (false, true, false),
            wire::LED_YELLOW => (true, true, false),
            wire::LED_RED => (true, false, false),
            _ => (false, false, true),
        };
        for (line, on) in [(&mut self.red, r), (&mut self.green, g), (&mut self.blue, b)] {
            if let Some(l) = line {
                if on {
                    l.on();
                } else {
                    l.off();
                }
            }
        }
    }
}

/// Load `/model` if there is one, else the built-in model; say which.
fn reload_model() {
    match model::load_file() {
        Ok(h) => {
            FILE_LOADS.fetch_add(1, Ordering::Relaxed);
            kprintln!("demo: model from /model ({} bytes of program, {} of weights, scratch {})", h.program_len, h.weights_len, h.scratch);
        }
        Err(e) => {
            model::use_builtin();
            kprintln!("demo: built-in model ({e})");
        }
    }
}

#[task(name = "demo-classify", prio = 2, stack = 8192, on = Placement::core(0))]
fn demo_classify(_: usize) {
    model::prepare();
    sleep_ms(2000); // the root filesystem mounts during boot
    reload_model();
    let mut leds = Leds::take();
    let mut state = rules::State::new();
    leds.show(state.led());
    // Gaps within the last five windows keep the rules' "gap" input up.
    let mut gap_age = u32::MAX;
    let mut last_at = timer::ticks();
    loop {
        if RELOAD.swap(false, Ordering::AcqRel) {
            reload_model();
        }
        let Some(job) = JOBS.recv_timeout(100) else {
            // A stream that stops for longer than the restart gap starts
            // its calibration again when it returns.
            if !state.calibrating() && timer::ticks().wrapping_sub(last_at) > rules::RESTART_GAP_MS / 10 {
                state.restart();
                LED.store(state.led() as u32, Ordering::Relaxed);
                leds.show(state.led());
            }
            continue;
        };
        last_at = timer::ticks();
        if job.gap {
            gap_age = 0;
        } else {
            gap_age = gap_age.saturating_add(1);
        }
        let recent_gap = gap_age < rules::MAJORITY_OF as u32;
        // SAFETY: the slot is ours until released below.
        let samples = unsafe { &(*core::ptr::addr_of!(SLOT_SAMPLES))[job.slot as usize] };
        let result = model::infer(samples);
        SLOT_BUSY[job.slot as usize].store(false, Ordering::Release);
        match result {
            Some((scores, us)) => {
                let class = rules::class_of(&scores);
                let confidence = rules::confidence(&scores);
                let led = state.push(class, confidence, recent_gap);
                LED.store(led as u32, Ordering::Relaxed);
                leds.show(led);
                LAST_CLASS.store(class as u32, Ordering::Relaxed);
                LAST_US.store(us, Ordering::Relaxed);
                PER_CLASS[class as usize].fetch_add(1, Ordering::Relaxed);
                answer(job.seq, job.src_ip, job.src_port, class, confidence, job.gap, us, scores);
            }
            None => {
                BLOCK_FAILED.fetch_add(1, Ordering::Relaxed);
                answer(job.seq, job.src_ip, job.src_port, wire::CLASS_UNKNOWN, 0, job.gap, 0, [0; 4]);
            }
        }
    }
}

/// The bus side of the demo: CAN0 at 500 kbit/s, a heartbeat every
/// second on identifier 0x321 (the LED state, the last class and its
/// confidence, the windows seen), and every frame received on 0x123
/// echoed back on 0x321 with its data, so a peer on the bus can check
/// the link without the console. Frames sent and received are counted
/// for `demo`.
static CAN_TX: AtomicU32 = AtomicU32::new(0);
static CAN_RX: AtomicU32 = AtomicU32::new(0);
static CAN_UP: AtomicBool = AtomicBool::new(false);
pub const CAN_HEARTBEAT_ID: u32 = 0x321;
pub const CAN_ECHO_ID: u32 = 0x123;

#[task(name = "demo-can", prio = 3, stack = 2048, on = Placement::core(0))]
fn demo_can(_: usize) {
    use thyra_drivers::mcxn::flexcan;
    sleep_ms(1000);
    if let Err(e) = flexcan::up(500_000, false) {
        return kprintln!("demo: CAN: {e}");
    }
    CAN_UP.store(true, Ordering::Release);
    let mut last_beat = timer::ticks();
    loop {
        if let Some(f) = flexcan::recv(20) {
            CAN_RX.fetch_add(1, Ordering::Relaxed);
            if f.id == CAN_ECHO_ID && !f.extended {
                let mut reply = f;
                reply.id = CAN_HEARTBEAT_ID;
                if flexcan::send(&reply, 200_000) {
                    CAN_TX.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if timer::ticks().wrapping_sub(last_beat) >= timer::TICK_HZ as u32 {
            last_beat = timer::ticks();
            let seen = SEEN.load(Ordering::Relaxed);
            let beat = flexcan::Frame::new(
                CAN_HEARTBEAT_ID,
                &[
                    LED.load(Ordering::Relaxed) as u8,
                    LAST_CLASS.load(Ordering::Relaxed) as u8,
                    0,
                    0,
                    seen as u8,
                    (seen >> 8) as u8,
                    (seen >> 16) as u8,
                    (seen >> 24) as u8,
                ],
            );
            if flexcan::send(&beat, 200_000) {
                CAN_TX.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

thyra_cmd::command!("demo", "demo [model | reload | poke REG VAL]: the NPU demo's state and counters; `model` runs the held-out check on the accelerator, `reload` re-reads /model, `poke` writes one of the block's registers (word index, hex)", |args| {
    let mut words = args.split_whitespace();
    match words.next() {
        Some("model") => return model::check(),
        Some("reload") => {
            RELOAD.store(true, Ordering::Release);
            return kprintln!("  the classifier reloads /model before its next window");
        }
        Some("poke") => {
            let reg = words.next().and_then(|w| w.parse::<u16>().ok());
            let val = words.next().and_then(|w| u32::from_str_radix(w.trim_start_matches("0x"), 16).ok());
            return match (reg, val) {
                (Some(r), Some(v)) => {
                    thyra_drivers::mcxn::npu::write_reg(r, v);
                    kprintln!("  word {r} <- {v:#010x}, reads back {:#010x}", thyra_drivers::mcxn::npu::read_reg(r));
                }
                _ => kprintln!("  usage: demo poke WORD HEXVAL"),
            };
        }
        _ => {}
    }
    match net::ip() {
        Some(ip) => kprintln!("  address {}.{}.{}.{}, windows on port {}, beacons to {}", ip[0], ip[1], ip[2], ip[3], wire::PORT_WINDOW, wire::PORT_BEACON),
        None => kprintln!("  no address yet (`net eth`)"),
    }
    kprintln!(
        "  beacons sent {}, failed to send {}",
        BEACONS_SENT.load(Ordering::Relaxed),
        BEACONS_FAILED.load(Ordering::Relaxed)
    );
    kprintln!(
        "  windows seen {}, answered {}, sequence gaps {}, dropped by the ring {}, queue full {}, malformed {}, block failed {}; upload datagrams {}, upload step {}",
        SEEN.load(Ordering::Relaxed),
        ANSWERED.load(Ordering::Relaxed),
        GAPS.load(Ordering::Relaxed),
        RING_DROPPED.load(Ordering::Relaxed),
        QUEUE_FULL.load(Ordering::Relaxed),
        BAD.load(Ordering::Relaxed),
        BLOCK_FAILED.load(Ordering::Relaxed),
        UPLOADS.load(Ordering::Relaxed),
        UPLOAD_STEP.load(Ordering::Relaxed)
    );
    let (irqs, irq_status) = thyra_drivers::mcxn::npu::irq_stats();
    let ticks = timer::ticks().max(1);
    kprintln!(
        "  core 0 idle {} % of {} s; block interrupts {irqs}, status seen {irq_status:#010x}",
        thyra_kernel::sched::idle_cpu_ticks(0).saturating_mul(100) / ticks,
        ticks / timer::TICK_HZ as u32
    );
    {
        let (fault, txe, rxe, _, _, irqs, over) = thyra_drivers::mcxn::flexcan::stats();
        kprintln!(
            "  CAN0 {}: sent {}, received {}, fault state {fault}, errors tx {txe} rx {rxe}, interrupts {irqs}, overruns {over}",
            if CAN_UP.load(Ordering::Acquire) { "up at 500 kbit/s" } else { "down" },
            CAN_TX.load(Ordering::Relaxed),
            CAN_RX.load(Ordering::Relaxed)
        );
    }
    let (from_file, plen, wlen) = model::source();
    kprintln!(
        "  model: {} ({plen} bytes of program, {wlen} of weights), loaded from the file {} times",
        if from_file { "/model" } else { "built in" },
        FILE_LOADS.load(Ordering::Relaxed)
    );
    let last = LAST_CLASS.load(Ordering::Relaxed) as usize;
    kprintln!(
        "  led {}, last verdict {} in {} us; verdicts normal {}, outer race {}, inner race {}, rolling element {}",
        match LED.load(Ordering::Relaxed) as u8 {
            wire::LED_BLUE => "blue (calibrating)",
            wire::LED_GREEN => "green",
            wire::LED_YELLOW => "yellow",
            _ => "red",
        },
        if last < 4 { wire::CLASS_NAMES[last] } else { "none yet" },
        LAST_US.load(Ordering::Relaxed),
        PER_CLASS[0].load(Ordering::Relaxed),
        PER_CLASS[1].load(Ordering::Relaxed),
        PER_CLASS[2].load(Ordering::Relaxed),
        PER_CLASS[3].load(Ordering::Relaxed)
    );
});
