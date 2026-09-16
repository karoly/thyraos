//! The FRDM-MCXN947 board application: the NPU demo's board side.
//!
//! A host tool (`tools/npu-demo`) streams accelerometer windows to
//! this board over Ethernet; the board classifies each on the eIQ
//! Neutron accelerator, shows the machine's state on the RGB LED and
//! answers every window with a verdict, so the host is both the demo's
//! page and its test. The plan, the wire format and the numbers that
//! judge each phase are in `docs/plan-npu-demo.md`.
//!
//! Three tasks. `demo-net` brings the link up and sends a beacon once
//! a second. `demo-rx` owns the window port: it checks each window's
//! header, notes sequence gaps, and hands the samples to `demo-classify`
//! through a kernel queue, so the port is drained while the block runs.
//! `demo-classify` runs the model on the accelerator (`model.rs`),
//! applies the LED rules (`wire::rules`), drives the three LEDs and
//! answers the window's sender with the verdict.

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

/// The ring the bound port delivers into: four full-size datagrams.
static mut RX_RING: [u8; 4 * net::UDP_SLOT] = [0; 4 * net::UDP_SLOT];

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
    // Let the boot banner and the platform's bring-up land first.
    sleep_ms(1500);
    if let Err(e) = net::up(net::Want::Wired) {
        kprintln!("demo: network: {e}; `net eth` by hand, then `demo`");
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

#[task(name = "demo-rx", prio = 2, stack = 6144, on = Placement::core(0))]
fn demo_rx(_: usize) {
    // SAFETY: this task is the ring's only user; the port keeps it forever.
    let ring = unsafe { &mut *core::ptr::addr_of_mut!(RX_RING) };
    let port = match net::udp_bind(wire::PORT_WINDOW, ring) {
        Ok(p) => p,
        Err(e) => return kprintln!("demo: {e}"),
    };
    let mut buf = [0u8; net::UDP_SLOT - 8];
    loop {
        let Some(d) = port.recv(&mut buf, 500) else { continue };
        RING_DROPPED.store(port.dropped.load(Ordering::Relaxed), Ordering::Relaxed);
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

#[task(name = "demo-classify", prio = 2, stack = 6144, on = Placement::core(0))]
fn demo_classify(_: usize) {
    let regions = model::prepare();
    let mut leds = Leds::take();
    let mut state = rules::State::new();
    leds.show(state.led());
    // Gaps within the last five windows keep the rules' "gap" input up.
    let mut gap_age = u32::MAX;
    let mut last_at = timer::ticks();
    loop {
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
        let result = model::infer(&regions, samples);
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

thyra_cmd::command!("demo", "demo [model [OFFSET] | poke REG VAL]: the NPU demo's state and counters; `model` runs the held-out check on the accelerator, `poke` writes one of the block's registers (word index, hex)", |args| {
    let mut words = args.split_whitespace();
    match words.next() {
        Some("model") => {
            let fourth = words.next().and_then(|w| u32::from_str_radix(w.trim_start_matches("0x"), 16).ok());
            return model::check(fourth);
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
        "  windows seen {}, answered {}, sequence gaps {}, dropped by the ring {}, queue full {}, malformed {}, block failed {}",
        SEEN.load(Ordering::Relaxed),
        ANSWERED.load(Ordering::Relaxed),
        GAPS.load(Ordering::Relaxed),
        RING_DROPPED.load(Ordering::Relaxed),
        QUEUE_FULL.load(Ordering::Relaxed),
        BAD.load(Ordering::Relaxed),
        BLOCK_FAILED.load(Ordering::Relaxed)
    );
    let (irqs, irq_status) = thyra_drivers::mcxn::npu::irq_stats();
    let ticks = timer::ticks().max(1);
    kprintln!(
        "  core 0 idle {} % of {} s; block interrupts {irqs}, status seen {irq_status:#010x}",
        thyra_kernel::sched::idle_cpu_ticks(0).saturating_mul(100) / ticks,
        ticks / timer::TICK_HZ as u32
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
