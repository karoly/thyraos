//! `npu-demo stream`: the prepared dataset's records to the board, the
//! verdicts back, and the tally: accuracy against the labels, per
//! class, the LED states seen, and the block's time. The knobs exist to
//! make every LED state reachable from a laptop: a gain, added noise, a
//! deliberate drop rate, a class subset. The records play in order,
//! whole, so the LED settles on each machine state in turn (the page's
//! server interleaves them instead). Phase 3's proof is `--held-out
//! --min-accuracy 90` over the held-out records.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::path::Path;
use std::time::{Duration, Instant};

use thyra_npu_demo_wire as wire;

use crate::dataset;

/// The model's numbers the host needs, from the trainer's `.json`
/// beside the blobs: the window, the rate, the input domain.
pub struct Model {
    pub window: usize,
    pub rate_hz: u16,
    pub domain_scale: f32,
    pub domain_zero: i8,
}

impl Model {
    /// A ten-line JSON with flat numeric fields needs no library.
    pub fn load(path: &Path) -> Result<Model, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let field = |name: &str| -> Result<f64, String> {
            let key = format!("\"{name}\":");
            let i = text.find(&key).ok_or_else(|| format!("{}: no {name}", path.display()))?;
            let rest = &text[i + key.len()..];
            let end = rest.find([',', '}', '\n']).unwrap_or(rest.len());
            rest[..end].trim().parse().map_err(|_| format!("{}: bad {name}", path.display()))
        };
        Ok(Model {
            window: field("window")? as usize,
            rate_hz: field("rate_hz")? as u16,
            domain_scale: field("domain_scale")? as f32,
            domain_zero: field("domain_zero")? as i8,
        })
    }
}

pub struct Options {
    pub board: Ipv4Addr,
    pub dir: std::path::PathBuf,
    pub model: Model,
    pub rate: f64,
    pub held_out: bool,
    pub class: Option<u8>,
    pub gain: f32,
    pub noise: f32,
    pub drop: f32,
    pub windows: Option<usize>,
    pub min_accuracy: Option<f64>,
    pub quiet: bool,
}

pub fn run(o: &Options) -> i32 {
    let ds = match dataset::load(&o.dir) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if ds.rate_hz != o.model.rate_hz {
        eprintln!("the records are at {} Hz, the model wants {}", ds.rate_hz, o.model.rate_hz);
        return 1;
    }
    let recs: Vec<&dataset::Recording> = ds
        .records
        .iter()
        .filter(|r| !o.held_out || r.held_out)
        .filter(|r| o.class.is_none_or(|c| r.class == c))
        .collect();
    let w = o.model.window;
    // Non-overlapping windows, with the gain and noise applied before
    // quantization, so the board sees what a louder or noisier sensor
    // would give it.
    let mut lcg: u32 = 0x9e37_79b9;
    let mut noise = move || {
        lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((lcg >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 3.464 // unit variance
    };
    let mut cuts: Vec<(u8, String, Vec<i8>)> = Vec::new();
    for r in &recs {
        let mut start = 0;
        while start + w <= r.samples.len() {
            let win = &r.samples[start..start + w];
            let mean = win.iter().sum::<f32>() / w as f32;
            let q = win
                .iter()
                .map(|&x| {
                    let v = ((x - mean) * o.gain + noise() * o.noise) / o.model.domain_scale;
                    (v.round() as i32 + o.model.domain_zero as i32).clamp(-128, 127) as i8
                })
                .collect();
            cuts.push((r.class, r.label.clone(), q));
            start += w;
        }
    }
    if cuts.is_empty() {
        eprintln!("no windows to stream");
        return 1;
    }
    // Interleave the records so the LED sees a machine changing state
    // rather than one long record after another: round-robin by record.
    let total = o.windows.unwrap_or(cuts.len()).min(cuts.len());
    let sock = match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("bind: {e}");
            return 1;
        }
    };
    sock.set_read_timeout(Some(Duration::from_millis(5))).ok();
    let to = SocketAddrV4::new(o.board, wire::PORT_WINDOW);
    let period = Duration::from_secs_f64(1.0 / o.rate);
    println!(
        "streaming {total} windows of {w} at {} Hz from {} records to {to} at {}/s (gain {}, noise {}, drop {})",
        ds.rate_hz,
        recs.len(),
        o.rate,
        o.gain,
        o.noise,
        o.drop
    );

    let mut header = wire::Window {
        axes: 1,
        label: wire::CLASS_UNKNOWN,
        seq: 0,
        rate_hz: ds.rate_hz,
        samples: w as u16,
        scale_micro: (o.model.domain_scale * 1e6).round() as u32,
        zero_point: o.model.domain_zero,
        speed: 50,
    };
    let mut datagram = vec![0u8; header.datagram_len()];
    let mut t = Tally { sent: BTreeMap::new(), confusion: [[0; 4]; 4], answered: 0, unknown: 0, leds: [0; 4], npu_us_sum: 0, rtt_sum: Duration::ZERO, board_dropped: 0, last_led: 255, margins_right: [0; 9], margins_wrong: [0; 9] };
    let mut rx = [0u8; 256];
    let mut drop_lcg: u32 = 7;
    let mut dropped_on_purpose = 0u32;
    let started = Instant::now();
    let mut next = started;

    for seq in 0..total as u32 {
        let (label, _name, q) = &cuts[seq as usize];
        header.seq = seq;
        header.label = *label;
        header.encode(&mut datagram).unwrap();
        for (d, s) in datagram[wire::WINDOW_HEADER_LEN..].iter_mut().zip(q.iter()) {
            *d = *s as u8;
        }
        drop_lcg = drop_lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        if ((drop_lcg >> 8) as f32 / (1u32 << 24) as f32) < o.drop {
            dropped_on_purpose += 1;
        } else {
            if let Err(e) = sock.send_to(&datagram, to) {
                eprintln!("send: {e}");
                return 1;
            }
            t.sent.insert(seq, (*label, Instant::now()));
        }
        next += period;
        while Instant::now() < next {
            receive(&sock, &mut t, &mut rx, o.quiet);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline && !t.sent.is_empty() {
        receive(&sock, &mut t, &mut rx, o.quiet);
    }
    let sent_total = total as u32 - dropped_on_purpose;
    let correct: u32 = (0..4).map(|k| t.confusion[k][k]).sum();
    let accuracy = if t.answered > 0 { 100.0 * correct as f64 / t.answered as f64 } else { 0.0 };
    println!(
        "sent {sent_total}, answered {}, lost {}, dropped on purpose {dropped_on_purpose}, unknown {}; board reports {} dropped",
        t.answered,
        sent_total - t.answered,
        t.unknown,
        t.board_dropped
    );
    if t.answered > 0 {
        println!(
            "accuracy {accuracy:.1} % ({correct} of {}); round trip {:.1} ms, block {} us per window",
            t.answered,
            t.rtt_sum.as_secs_f64() * 1000.0 / t.answered as f64,
            t.npu_us_sum / t.answered as u64
        );
        println!("confusion (rows true: normal, outer race, inner race, rolling element):");
        for row in &t.confusion {
            println!("  {:5} {:5} {:5} {:5}", row[0], row[1], row[2], row[3]);
        }
        println!("led: blue {}, green {}, yellow {}, red {}", t.leds[0], t.leds[1], t.leds[2], t.leds[3]);
        println!("margin between the top two scores, 0 to 8+: right {:?}, wrong {:?}", t.margins_right, t.margins_wrong);
    }
    if let Some(min) = o.min_accuracy {
        if accuracy < min {
            println!("FAIL: below {min} %");
            return 1;
        }
        println!("PASS");
    }
    0
}

/// What the verdicts add up to.
struct Tally {
    /// Windows awaiting their verdict: label and send time by sequence.
    sent: BTreeMap<u32, (u8, Instant)>,
    confusion: [[u32; 4]; 4],
    answered: u32,
    unknown: u32,
    leds: [u32; 4],
    npu_us_sum: u64,
    rtt_sum: Duration,
    board_dropped: u32,
    last_led: u8,
    /// The margin between the top two scores, by whether the verdict
    /// was right: what "confident" should mean, from data.
    margins_right: [u32; 9],
    margins_wrong: [u32; 9],
}

/// Take in every verdict waiting on the socket.
fn receive(sock: &UdpSocket, t: &mut Tally, rx: &mut [u8; 256], quiet: bool) {
    while let Ok((n, _)) = sock.recv_from(rx) {
        let Some(v) = wire::Verdict::decode(&rx[..n]) else { continue };
        let Some((label, at)) = t.sent.remove(&v.seq) else { continue };
        t.answered += 1;
        t.rtt_sum += at.elapsed();
        t.npu_us_sum += v.npu_us as u64;
        if (v.class as usize) < 4 {
            t.confusion[label as usize][v.class as usize] += 1;
            let mut sorted = v.scores;
            sorted.sort_unstable_by(|a, b| b.cmp(a));
            let margin = ((sorted[0] - sorted[1]) as usize).min(8);
            if v.class == label {
                t.margins_right[margin] += 1;
            } else {
                t.margins_wrong[margin] += 1;
            }
        } else {
            t.unknown += 1;
        }
        if (v.led as usize) < 4 {
            t.leds[v.led as usize] += 1;
        }
        t.board_dropped = v.dropped;
        if v.led != t.last_led && !quiet {
            println!(
                "  window {}: led {} ({}, confidence {}, {} us, label {})",
                v.seq,
                crate::led_name(v.led),
                if (v.class as usize) < 4 { wire::CLASS_NAMES[v.class as usize] } else { "unknown" },
                v.confidence,
                v.npu_us,
                wire::CLASS_NAMES[label as usize]
            );
            t.last_led = v.led;
        }
    }
}
