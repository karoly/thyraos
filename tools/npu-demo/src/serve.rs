//! `npu-demo serve`: the demo's page. One thread streams the records
//! to the board under live controls and keeps a tally; a plain HTTP
//! server on the standard library hands out the embedded page, its
//! status as JSON, and takes the controls back. No framework, no
//! dependency.
//!
//! The page's one real control is the bearing's wear, a slider from
//! none to severe, and where it wears. The wear maps onto the
//! dataset's depths: the healthy bearing at the left, then the chosen
//! fault at its four milled depths. Between two depths the windows are
//! drawn from both in proportion, so the board sees a fault that comes
//! on gradually, and its warning state has something to show. Rate,
//! gain, noise and a drop rate stay under an "advanced" fold.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use thyra_npu_demo_wire as wire;

use crate::dataset;
use crate::stream::Model;

const PAGE: &str = include_str!("page.html");

#[derive(Clone)]
struct Controls {
    /// The board the windows go to; the page can change it.
    board: Ipv4Addr,
    /// The bearing's wear, 0 (none) to 100 (severe).
    wear: f32,
    /// Which part wears out: "OR", "IR" or "RE", as the records name them.
    fault: String,
    rate: f64,
    gain: f32,
    noise: f32,
    drop: f32,
    paused: bool,
    reset: bool,
}

/// A record's place on the wear line: its component ("EE" healthy,
/// "OR", "IR", "RE") and depth 0 to 4, from a name like
/// `10_500_S1_OR_F3_R1_Rod_1`.
fn place(label: &str) -> Option<(String, u8)> {
    let f: Vec<&str> = label.split('_').collect();
    if f.len() < 5 {
        return None;
    }
    let depth = f[4].strip_prefix('F')?.parse().ok()?;
    Some((f[3].to_string(), depth))
}

#[derive(Default, Clone)]
struct Status {
    board: String,
    window: usize,
    rate_hz: u16,
    led: u8,
    verdict: u8,
    confidence: u8,
    label: u8,
    record: String,
    /// What is playing, in words.
    truth: String,
    /// When the last verdict came, so the page can say the board is quiet.
    last_answer: Option<Instant>,
    npu_us: u32,
    rtt_ms: f64,
    sent: u32,
    answered: u32,
    correct: u32,
    board_dropped: u32,
    leds: [u32; 4],
    confusion: [[u32; 4]; 4],
    wave: Vec<i8>,
    /// (class said, led, right) per verdict, the last 120.
    history: Vec<(u8, u8, bool)>,
}

pub fn run(board: Ipv4Addr, dir: &std::path::Path, model: Model, http_port: u16) -> i32 {
    let ds = match dataset::load(dir) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if ds.rate_hz != model.rate_hz {
        eprintln!("the records are at {} Hz, the model wants {}", ds.rate_hz, model.rate_hz);
        return 1;
    }
    let controls = Arc::new(Mutex::new(Controls { board, wear: 0.0, fault: "OR".to_string(), rate: 3.0, gain: 1.0, noise: 0.0, drop: 0.0, paused: false, reset: false }));
    let status = Arc::new(Mutex::new(Status { board: board.to_string(), window: model.window, rate_hz: model.rate_hz, verdict: 255, label: 255, ..Default::default() }));
    {
        let (controls, status) = (controls.clone(), status.clone());
        std::thread::spawn(move || streamer(ds, model, controls, status));
    }
    let listener = match TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, http_port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("http bind: {e}");
            return 1;
        }
    };
    println!("the page is at http://localhost:{http_port}/  (board {board})");
    for conn in listener.incoming() {
        let Ok(mut c) = conn else { continue };
        let mut buf = [0u8; 2048];
        let n = c.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
        let (kind, body) = if path.starts_with("/status") {
            ("application/json", status_json(&status.lock().unwrap()))
        } else if path.starts_with("/set?") {
            let mut c = controls.lock().unwrap();
            for kv in path[5..].split('&') {
                let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                match k {
                    "board" => {
                        if let Ok(ip) = v.parse::<Ipv4Addr>() {
                            if ip != c.board {
                                c.board = ip;
                                c.reset = true;
                            }
                        }
                    }
                    "wear" => c.wear = v.parse::<f32>().unwrap_or(0.0).clamp(0.0, 100.0),
                    "fault" if ["OR", "IR", "RE"].contains(&v) => c.fault = v.to_string(),
                    "rate" => c.rate = v.parse::<f64>().unwrap_or(3.0).clamp(0.2, 50.0),
                    "gain" => c.gain = v.parse::<f32>().unwrap_or(1.0).clamp(0.0, 10.0),
                    "noise" => c.noise = v.parse::<f32>().unwrap_or(0.0).clamp(0.0, 127.0),
                    "drop" => c.drop = v.parse::<f32>().unwrap_or(0.0).clamp(0.0, 100.0) / 100.0,
                    "paused" => c.paused = v == "1",
                    _ => {}
                }
            }
            ("text/plain", "ok".to_string())
        } else if path.starts_with("/reset") {
            controls.lock().unwrap().reset = true;
            ("text/plain", "ok".to_string())
        } else {
            ("text/html; charset=utf-8", PAGE.to_string())
        };
        let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len());
        let _ = c.write_all(body.as_bytes());
    }
    0
}

fn status_json(s: &Status) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str(&format!(
        "{{\"board\":\"{}\",\"quiet_ms\":{},\"window\":{},\"rate_hz\":{},\"led\":{},\"verdict\":{},\"confidence\":{},\"label\":{},\"record\":\"{}\",\"truth\":\"{}\",\"npu_us\":{},\"rtt_ms\":{:.2},\"sent\":{},\"answered\":{},\"lost\":{},\"correct\":{},\"board_dropped\":{},\"leds\":[{},{},{},{}],\"confusion\":[",
        s.board, s.last_answer.map_or(-1, |t| t.elapsed().as_millis() as i64), s.window, s.rate_hz, s.led, s.verdict, s.confidence, s.label, s.record, s.truth, s.npu_us, s.rtt_ms, s.sent, s.answered,
        s.sent.saturating_sub(s.answered), s.correct, s.board_dropped, s.leds[0], s.leds[1], s.leds[2], s.leds[3]
    ));
    for (k, row) in s.confusion.iter().enumerate() {
        out.push_str(&format!("{}[{},{},{},{}]", if k > 0 { "," } else { "" }, row[0], row[1], row[2], row[3]));
    }
    out.push_str("],\"wave\":[");
    for (i, q) in s.wave.iter().enumerate() {
        out.push_str(&format!("{}{}", if i > 0 { "," } else { "" }, q));
    }
    out.push_str("],\"history\":[");
    for (i, (c, l, r)) in s.history.iter().enumerate() {
        out.push_str(&format!("{}[{},{},{}]", if i > 0 { "," } else { "" }, c, l, r));
    }
    out.push_str("]}");
    out
}

/// The streaming thread: windows round-robin over the chosen records,
/// quantized at send time under the live gain and noise, verdicts
/// folded into the status.
fn streamer(ds: dataset::Dataset, model: Model, controls: Arc<Mutex<Controls>>, status: Arc<Mutex<Status>>) {
    let w = model.window;
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).expect("udp socket");
    sock.set_read_timeout(Some(Duration::from_millis(5))).ok();
    let mut header = wire::Window {
        axes: 1,
        label: wire::CLASS_UNKNOWN,
        seq: 0,
        rate_hz: ds.rate_hz,
        samples: w as u16,
        scale_micro: (model.domain_scale * 1e6).round() as u32,
        zero_point: model.domain_zero,
        speed: 50,
    };
    let mut datagram = vec![0u8; header.datagram_len()];
    let mut lcg: u32 = 0x9e37_79b9;
    let mut rand = move || {
        lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (lcg >> 8) as f32 / (1u32 << 24) as f32
    };
    let mut sent: std::collections::BTreeMap<u32, (u8, Instant)> = Default::default();
    let mut rx = [0u8; 256];
    let mut seq = 0u32;
    let mut cursor: Vec<usize> = vec![0; ds.records.len()];
    let mut turn = 0usize;
    let mut next = Instant::now();
    let places: Vec<Option<(String, u8)>> = ds.records.iter().map(|r| place(&r.label)).collect();
    let depth_words = ["healthy", "slight wear", "moderate wear", "heavy wear", "severe wear, the worst recorded"];
    let comp_words = |c: &str| match c {
        "OR" => "outer race",
        "IR" => "inner race",
        "RE" => "rolling element",
        _ => "healthy",
    };
    loop {
        let c = controls.lock().unwrap().clone();
        let to = SocketAddrV4::new(c.board, wire::PORT_WINDOW);
        if c.reset {
            let mut s = status.lock().unwrap();
            let keep = (s.window, s.rate_hz);
            *s = Status { board: c.board.to_string(), window: keep.0, rate_hz: keep.1, verdict: 255, label: 255, ..Default::default() };
            controls.lock().unwrap().reset = false;
            sent.clear();
        }
        let period = Duration::from_secs_f64(1.0 / c.rate);
        if !c.paused {
            // The wear picks a depth. The dataset's shallowest fault is
            // already a milled defect the classifier detects, so the
            // first stretch of the slider plays the healthy bearing
            // alone, the shallow fault blends in just below "slight" (the
            // warning shows there), and the four depths share the rest,
            // each blending into the next in proportion to the position.
            let pos = if c.wear < 15.0 {
                0.0
            } else if c.wear < 30.0 {
                (c.wear - 15.0) / 15.0
            } else {
                1.0 + (c.wear - 30.0) / 70.0 * 3.0
            };
            let lower = (pos.floor() as u8).min(4);
            let depth = if lower < 4 && rand() < pos - lower as f32 { lower + 1 } else { lower };
            let want = if depth == 0 { ("EE".to_string(), 0) } else { (c.fault.clone(), depth) };
            let eligible: Vec<usize> = (0..ds.records.len()).filter(|&i| places[i].as_ref() == Some(&want)).collect();
            let truth = if depth == 0 { depth_words[0].to_string() } else { format!("{}, {}", comp_words(&want.0), depth_words[depth as usize]) };
            if !eligible.is_empty() {
                turn = (turn + 1) % eligible.len();
                let ri = eligible[turn];
                let rec = &ds.records[ri];
                if cursor[ri] + w > rec.samples.len() {
                    cursor[ri] = 0;
                }
                let win = &rec.samples[cursor[ri]..cursor[ri] + w];
                cursor[ri] += w;
                let mean = win.iter().sum::<f32>() / w as f32;
                let q: Vec<i8> = win
                    .iter()
                    .map(|&x| {
                        let noise = (rand() - 0.5) * 3.464 * c.noise;
                        let v = ((x - mean) * c.gain) / model.domain_scale + noise;
                        (v.round() as i32 + model.domain_zero as i32).clamp(-128, 127) as i8
                    })
                    .collect();
                header.seq = seq;
                header.label = rec.class;
                header.encode(&mut datagram).unwrap();
                for (d, s) in datagram[wire::WINDOW_HEADER_LEN..].iter_mut().zip(q.iter()) {
                    *d = *s as u8;
                }
                if rand() >= c.drop && sock.send_to(&datagram, to).is_ok() {
                    sent.insert(seq, (rec.class, Instant::now()));
                    let mut s = status.lock().unwrap();
                    s.sent += 1;
                    s.label = rec.class;
                    s.record = rec.label.clone();
                    s.truth = truth;
                    s.wave = q;
                }
                seq = seq.wrapping_add(1);
            }
        }
        next += period;
        while Instant::now() < next {
            while let Ok((n, _)) = sock.recv_from(&mut rx) {
                let Some(v) = wire::Verdict::decode(&rx[..n]) else { continue };
                let Some((label, at)) = sent.remove(&v.seq) else { continue };
                let mut s = status.lock().unwrap();
                s.answered += 1;
                s.last_answer = Some(Instant::now());
                s.rtt_ms = at.elapsed().as_secs_f64() * 1000.0;
                s.npu_us = v.npu_us;
                s.led = v.led;
                s.verdict = v.class;
                s.confidence = v.confidence;
                s.board_dropped = v.dropped;
                if (v.led as usize) < 4 {
                    s.leds[v.led as usize] += 1;
                }
                let right = v.class == label;
                if (v.class as usize) < 4 {
                    s.confusion[label as usize][v.class as usize] += 1;
                    if right {
                        s.correct += 1;
                    }
                }
                s.history.push((v.class, v.led, right));
                if s.history.len() > 120 {
                    s.history.remove(0);
                }
            }
            // Forget windows the board never answered, after a second.
            sent.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(2));
        }
        if Instant::now() > next + Duration::from_secs(1) {
            next = Instant::now();
        }
    }
}
