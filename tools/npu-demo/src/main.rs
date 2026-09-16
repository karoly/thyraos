//! The NPU demo's host side. Phase 1: prove that datagrams reach a task
//! on the board and come back.
//!
//!   npu-demo discover [--secs N] [--broadcast A.B.C.D]
//!       Find boards: listen for their beacons, and broadcast a probe
//!       window that each board answers unicast (that path works behind
//!       a host firewall that drops unsolicited datagrams).
//!   npu-demo check --board IP [--windows N] [--rate PER_S] [--soak SECS]
//!       Stream synthetic windows (--axes 1 or 3), collect the verdicts, report what was
//!       answered, lost, or answered late, and exit non-zero on any loss.
//!       With --soak, stream for that many seconds instead of N windows.
//!   npu-demo dataset --dir PATH [--samples W]
//!       What the prepared dataset directory holds, and the window
//!       count at that cut (the reader is `dataset.rs`).
//!   npu-demo stream --board IP --dir PATH --model model.json [--rate PER_S]
//!       [--held-out] [--class K] [--gain G] [--noise S] [--drop P]
//!       [--windows N] [--min-accuracy PCT] [--quiet]
//!       The records to the board, the verdicts back, the accuracy and
//!       the LED states seen (`stream.rs`); exits non-zero below the
//!       accuracy bar when one is given.
//!
//!   npu-demo serve --dir PATH --model model.json [--board IP] [--http PORT]
//!       The demo's page at http://localhost:8080/: the stream under
//!       live controls, the verdicts, the LED, the tally (`serve.rs`,
//!       `page.html`). The board's address can be set on the page.
//!
//!   npu-demo model pack --dir MODELDIR --out model.bin [--scratch N]
//!   npu-demo model put --board IP --file model.bin
//!   npu-demo model remove --board IP
//!       The model as a file on the board (`modelfile.rs`): built from
//!       a model directory, sent to /model, or removed so the board
//!       falls back to the model in its image.
//!
//! Standard library only (docs/plan-npu-demo.md).

mod dataset;
mod modelfile;
mod serve;
mod stream;

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use thyra_npu_demo_wire as wire;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match args.get(1).map(String::as_str) {
        Some("discover") => discover(arg(&args, "--secs").and_then(|s| s.parse().ok()).unwrap_or(5)),
        Some("check") => check(&args),
        Some("dataset") => match arg(&args, "--dir") {
            Some(dir) => dataset::inventory(std::path::Path::new(&dir), arg(&args, "--samples").and_then(|s| s.parse().ok()).unwrap_or(256)),
            None => {
                eprintln!("usage: npu-demo dataset --dir PATH [--samples W]");
                2
            }
        },
        Some("stream") => {
            let board = arg(&args, "--board").and_then(|s| s.parse::<Ipv4Addr>().ok());
            let dir = arg(&args, "--dir");
            let model = arg(&args, "--model").map(|m| stream::Model::load(std::path::Path::new(&m)));
            match (board, dir, model) {
                (Some(board), Some(dir), Some(Ok(model))) => stream::run(&stream::Options {
                    board,
                    dir: std::path::PathBuf::from(dir),
                    model,
                    rate: arg(&args, "--rate").and_then(|s| s.parse().ok()).unwrap_or(3.0),
                    held_out: args.iter().any(|a| a == "--held-out"),
                    class: arg(&args, "--class").and_then(|s| s.parse().ok()),
                    gain: arg(&args, "--gain").and_then(|s| s.parse().ok()).unwrap_or(1.0),
                    noise: arg(&args, "--noise").and_then(|s| s.parse().ok()).unwrap_or(0.0),
                    drop: arg(&args, "--drop").and_then(|s| s.parse().ok()).unwrap_or(0.0),
                    windows: arg(&args, "--windows").and_then(|s| s.parse().ok()),
                    min_accuracy: arg(&args, "--min-accuracy").and_then(|s| s.parse().ok()),
                    quiet: args.iter().any(|a| a == "--quiet"),
                }),
                (_, _, Some(Err(e))) => {
                    eprintln!("{e}");
                    1
                }
                _ => {
                    eprintln!("usage: npu-demo stream --board IP --dir PATH --model model.json [--rate PER_S] [--held-out] [--class K] [--gain G] [--noise S] [--drop P] [--windows N] [--min-accuracy PCT] [--quiet]");
                    2
                }
            }
        }
        Some("serve") => {
            // The board's address may also be set from the page.
            let board = Some(arg(&args, "--board").and_then(|s| s.parse::<Ipv4Addr>().ok()).unwrap_or(Ipv4Addr::UNSPECIFIED));
            let dir = arg(&args, "--dir");
            let model = arg(&args, "--model").map(|m| stream::Model::load(std::path::Path::new(&m)));
            match (board, dir, model) {
                (Some(board), Some(dir), Some(Ok(model))) => serve::run(board, std::path::Path::new(&dir), model, arg(&args, "--http").and_then(|s| s.parse().ok()).unwrap_or(8080)),
                (_, _, Some(Err(e))) => {
                    eprintln!("{e}");
                    1
                }
                _ => {
                    eprintln!("usage: npu-demo serve --dir PATH --model model.json [--board IP] [--http PORT]");
                    2
                }
            }
        }
        Some("model") => {
            let board = arg(&args, "--board").and_then(|s| s.parse::<Ipv4Addr>().ok());
            match (args.get(2).map(String::as_str), board, arg(&args, "--dir"), arg(&args, "--out"), arg(&args, "--file")) {
                (Some("pack"), _, Some(dir), Some(out), _) => modelfile::pack(std::path::Path::new(&dir), std::path::Path::new(&out), arg(&args, "--scratch").and_then(|s| s.parse().ok()).unwrap_or(2880)),
                (Some("put"), Some(board), _, _, Some(file)) => modelfile::put(board, std::path::Path::new(&file)),
                (Some("remove"), Some(board), _, _, _) => modelfile::remove(board),
                _ => {
                    eprintln!("usage: npu-demo model pack --dir MODELDIR --out model.bin [--scratch N]");
                    eprintln!("       npu-demo model put --board IP --file model.bin");
                    eprintln!("       npu-demo model remove --board IP");
                    2
                }
            }
        }
        _ => {
            eprintln!("usage: npu-demo discover [--secs N]");
            eprintln!("       npu-demo check --board IP [--windows N] [--rate PER_S] [--soak SECS] [--samples W] [--axes 1|3]");
            eprintln!("       npu-demo dataset --dir PATH [--samples W]");
            eprintln!("       npu-demo stream --board IP --dir PATH --model model.json [options]");
            eprintln!("       npu-demo serve --dir PATH --model model.json [--board IP] [--http PORT]");
            eprintln!("       npu-demo model pack|put|remove ...");
            2
        }
    };
    std::process::exit(code);
}

/// Find boards two ways at once: listen for their beacons, and
/// broadcast a probe window that every board answers with a verdict
/// sent back unicast. The second works where a host firewall drops
/// unsolicited datagrams (a reply to our own socket is let through),
/// which is the common case on a laptop.
fn discover(secs: u64) -> i32 {
    let beacons = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, wire::PORT_BEACON)).ok();
    if let Some(b) = &beacons {
        b.set_broadcast(true).ok();
        b.set_read_timeout(Some(Duration::from_millis(100))).ok();
    }
    let probe = match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("bind: {e}");
            return 1;
        }
    };
    probe.set_broadcast(true).ok();
    probe.set_read_timeout(Some(Duration::from_millis(100))).ok();
    // A minimal probe window: one sample per axis, sequence all-ones.
    let header = wire::Window { axes: 1, label: wire::CLASS_UNKNOWN, seq: u32::MAX, rate_hz: 0, samples: 1, scale_micro: 0, zero_point: 0, speed: 0 };
    let mut datagram = vec![0u8; header.datagram_len()];
    header.encode(&mut datagram).unwrap();
    // Probe the limited broadcast and every interface's own directed
    // broadcast. A host whose default route is a VPN tunnel sends
    // 255.255.255.255 into the tunnel, so the directed form is the one
    // that reaches a board on the LAN; the interfaces come from
    // `ifconfig` (macOS, BSD) or `ip -4 addr` (Linux), since the
    // standard library cannot list them.
    // And, because a laptop firewall drops the reply to a broadcast
    // send (no outbound flow to match it against) while it passes the
    // reply to a unicast one, also sweep every host of each interface's
    // network with a unicast probe: a few hundred tiny datagrams on a
    // LAN, each answered through a flow the firewall accepts. That sweep
    // is the path that works on this laptop; the broadcasts stay for
    // hosts without such a firewall.
    let mut targets = vec![SocketAddrV4::new(Ipv4Addr::BROADCAST, wire::PORT_WINDOW)];
    let mut sweeps: Vec<(Ipv4Addr, u32)> = Vec::new();
    for (bcast, mask) in interface_networks() {
        targets.push(SocketAddrV4::new(bcast, wire::PORT_WINDOW));
        let hosts = !mask;
        if hosts >= 2 && hosts <= 4096 {
            sweeps.push((bcast, mask));
        }
    }
    if let Some(b) = arg(&std::env::args().collect::<Vec<_>>(), "--broadcast").and_then(|s| s.parse::<Ipv4Addr>().ok()) {
        targets.push(SocketAddrV4::new(b, wire::PORT_WINDOW));
    }
    targets.dedup();
    println!(
        "probing {} and listening for beacons on port {} for {secs} s",
        targets.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(", "),
        wire::PORT_BEACON
    );
    let end = Instant::now() + Duration::from_secs(secs);
    let mut next_probe = Instant::now();
    let mut buf = [0u8; 256];
    let mut found: BTreeMap<Ipv4Addr, String> = BTreeMap::new();
    while Instant::now() < end {
        if Instant::now() >= next_probe {
            for to in &targets {
                let _ = probe.send_to(&datagram, to);
            }
            for (bcast, mask) in &sweeps {
                let base = u32::from(*bcast) & *mask;
                for h in 1..!*mask {
                    let ip = Ipv4Addr::from(base | h);
                    let _ = probe.send_to(&datagram, SocketAddrV4::new(ip, wire::PORT_WINDOW));
                }
            }
            next_probe += Duration::from_secs(1);
        }
        if let Ok((n, from)) = probe.recv_from(&mut buf) {
            if let (Some(v), std::net::SocketAddr::V4(a)) = (wire::Verdict::decode(&buf[..n]), from) {
                found.entry(*a.ip()).or_insert_with(|| format!("answered the probe: led {}, seen {}, dropped {}", led_name(v.led), v.seen, v.dropped));
            }
        }
        if let Some(b) = &beacons {
            if let Ok((n, _)) = b.recv_from(&mut buf) {
                if let Some(k) = wire::Beacon::decode(&buf[..n]) {
                    let ip = Ipv4Addr::new(k.ip[0], k.ip[1], k.ip[2], k.ip[3]);
                    found.entry(ip).or_insert_with(|| format!("beacon: led {}, up {} s, seen {}, dropped {}", led_name(k.led), k.uptime_s, k.seen, k.dropped));
                }
            }
        }
    }
    for (ip, how) in &found {
        println!("  board {ip}: {how}");
    }
    if found.is_empty() {
        println!("no board answered");
        1
    } else {
        0
    }
}

/// Every IPv4 network the host's interfaces carry, as (broadcast
/// address, netmask), from the system's own tools (`ifconfig` on macOS
/// and BSD, `ip -4 addr` on Linux); empty if neither runs.
fn interface_networks() -> Vec<(Ipv4Addr, u32)> {
    let mut out: Vec<(Ipv4Addr, u32)> = Vec::new();
    for (cmd, args) in [("ifconfig", vec![]), ("ip", vec!["-4", "addr"])] {
        let Ok(o) = std::process::Command::new(cmd).args(&args).output() else { continue };
        let text = String::from_utf8_lossy(&o.stdout);
        for line in text.lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            let mut bcast = None;
            let mut mask = None;
            for (i, w) in words.iter().enumerate() {
                if (*w == "broadcast" || *w == "brd") && i + 1 < words.len() {
                    bcast = words[i + 1].parse::<Ipv4Addr>().ok();
                }
                // ifconfig: `netmask 0xffffff00`; ip: `inet a.b.c.d/24`.
                if *w == "netmask" && i + 1 < words.len() {
                    mask = u32::from_str_radix(words[i + 1].trim_start_matches("0x"), 16).ok();
                }
                if *w == "inet" && i + 1 < words.len() {
                    if let Some((_, bits)) = words[i + 1].split_once('/') {
                        if let Ok(b) = bits.parse::<u32>() {
                            mask = Some(if b == 0 { 0 } else { u32::MAX << (32 - b) });
                        }
                    }
                }
            }
            if let (Some(b), Some(m)) = (bcast, mask) {
                if !out.iter().any(|(x, _)| *x == b) {
                    out.push((b, m));
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

fn led_name(l: u8) -> &'static str {
    match l {
        wire::LED_BLUE => "blue",
        wire::LED_GREEN => "green",
        wire::LED_YELLOW => "yellow",
        _ => "red",
    }
}

fn check(args: &[String]) -> i32 {
    let Some(board) = arg(args, "--board").and_then(|s| s.parse::<Ipv4Addr>().ok()) else {
        eprintln!("check: --board IP is required (see `npu-demo discover`)");
        return 2;
    };
    let windows: u32 = arg(args, "--windows").and_then(|s| s.parse().ok()).unwrap_or(300);
    let rate: f64 = arg(args, "--rate").and_then(|s| s.parse().ok()).unwrap_or(3.0);
    let soak: Option<u64> = arg(args, "--soak").and_then(|s| s.parse().ok());
    let samples: u16 = arg(args, "--samples").and_then(|s| s.parse().ok()).unwrap_or(480);
    let axes: u8 = arg(args, "--axes").and_then(|s| s.parse().ok()).unwrap_or(1);
    if samples == 0 || axes == 0 || axes > wire::AXES_MAX || samples as usize * axes as usize > wire::MAX_SAMPLE_BYTES {
        eprintln!("check: --samples times --axes must be 1 to {}", wire::MAX_SAMPLE_BYTES);
        return 2;
    }

    let sock = match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("bind: {e}");
            return 1;
        }
    };
    sock.set_read_timeout(Some(Duration::from_millis(20))).ok();
    let to = SocketAddrV4::new(board, wire::PORT_WINDOW);
    let period = Duration::from_secs_f64(1.0 / rate);
    let total = match soak {
        Some(s) => ((s as f64) * rate) as u32,
        None => windows,
    };
    println!(
        "streaming {total} windows of {samples} samples x {axes} axes to {to} at {rate}/s ({} bytes each)",
        wire::WINDOW_HEADER_LEN + samples as usize * axes as usize
    );

    let mut header = wire::Window {
        axes,
        label: wire::CLASS_UNKNOWN,
        seq: 0,
        rate_hz: 5000,
        samples,
        scale_micro: 3922,
        zero_point: 0,
        speed: 50,
    };
    let mut datagram = vec![0u8; header.datagram_len()];
    let mut sent_at: BTreeMap<u32, Instant> = BTreeMap::new();
    let mut answered = 0u32;
    let mut late = 0u32;
    let mut gaps_reported = 0u32;
    let mut rtt_max = Duration::ZERO;
    let mut rtt_sum = Duration::ZERO;
    let mut rx = [0u8; 256];
    let started = Instant::now();
    let mut next = started;
    let mut lcg: u32 = 0x1234_5678;

    let mut receive = |sock: &UdpSocket, sent_at: &mut BTreeMap<u32, Instant>, answered: &mut u32, late: &mut u32, gaps: &mut u32, rtt_max: &mut Duration, rtt_sum: &mut Duration| {
        while let Ok((n, _)) = sock.recv_from(&mut rx) {
            let Some(v) = wire::Verdict::decode(&rx[..n]) else { continue };
            if let Some(t) = sent_at.remove(&v.seq) {
                let rtt = t.elapsed();
                if rtt > Duration::from_secs(1) {
                    *late += 1;
                }
                *rtt_max = (*rtt_max).max(rtt);
                *rtt_sum += rtt;
                *answered += 1;
            }
            if v.flags & wire::FLAG_GAP != 0 {
                *gaps += 1;
            }
        }
    };

    for seq in 0..total {
        header.seq = seq;
        header.encode(&mut datagram).unwrap();
        for b in datagram[wire::WINDOW_HEADER_LEN..].iter_mut() {
            lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *b = (lcg >> 24) as u8;
        }
        if let Err(e) = sock.send_to(&datagram, to) {
            eprintln!("send: {e}");
            return 1;
        }
        sent_at.insert(seq, Instant::now());
        // Pace the stream, receiving verdicts while we wait.
        next += period;
        while Instant::now() < next {
            receive(&sock, &mut sent_at, &mut answered, &mut late, &mut gaps_reported, &mut rtt_max, &mut rtt_sum);
        }
        if seq % 100 == 99 {
            println!(
                "  {} sent, {answered} answered, {} outstanding, {} s",
                seq + 1,
                sent_at.len(),
                started.elapsed().as_secs()
            );
        }
    }
    // Give the last verdicts a second to arrive.
    let grace = Instant::now() + Duration::from_secs(1);
    while Instant::now() < grace {
        receive(&sock, &mut sent_at, &mut answered, &mut late, &mut gaps_reported, &mut rtt_max, &mut rtt_sum);
    }
    let lost = sent_at.len() as u32;
    let avg = if answered > 0 { rtt_sum / answered } else { Duration::ZERO };
    println!(
        "sent {total}, answered {answered}, lost {lost}, late {late}; board reported {gaps_reported} gaps; round trip avg {:.2} ms, max {:.2} ms; {} s",
        avg.as_secs_f64() * 1e3,
        rtt_max.as_secs_f64() * 1e3,
        started.elapsed().as_secs()
    );
    if lost == 0 && late == 0 {
        println!("PASS");
        0
    } else {
        println!("FAIL");
        1
    }
}
