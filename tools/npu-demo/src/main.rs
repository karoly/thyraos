//! The NPU demo's host side. Phase 1: prove that datagrams reach a task
//! on the board and come back.
//!
//!   npu-demo discover [--secs N]
//!       Find boards: listen for their beacons, and broadcast a probe
//!       window that each board answers unicast (that path works behind
//!       a host firewall that drops unsolicited datagrams).
//!   npu-demo check --board IP [--windows N] [--rate PER_S] [--soak SECS]
//!       Stream synthetic windows, collect the verdicts, report what was
//!       answered, lost, or answered late, and exit non-zero on any loss.
//!       With --soak, stream for that many seconds instead of N windows.
//!
//! Standard library only. The dataset reader and the page follow in the
//! later phases (docs/plan-npu-demo.md).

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
        _ => {
            eprintln!("usage: npu-demo discover [--secs N]");
            eprintln!("       npu-demo check --board IP [--windows N] [--rate PER_S] [--soak SECS] [--samples W]");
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
    let header = wire::Window { label: wire::CLASS_UNKNOWN, seq: u32::MAX, rate_hz: 0, samples: 1, scale_micro: 0, zero_point: 0, speed: 0 };
    let mut datagram = vec![0u8; header.datagram_len()];
    header.encode(&mut datagram).unwrap();
    let to = SocketAddrV4::new(Ipv4Addr::BROADCAST, wire::PORT_WINDOW);
    println!("probing {to} and listening for beacons on port {} for {secs} s", wire::PORT_BEACON);
    let end = Instant::now() + Duration::from_secs(secs);
    let mut next_probe = Instant::now();
    let mut buf = [0u8; 256];
    let mut found: BTreeMap<Ipv4Addr, String> = BTreeMap::new();
    while Instant::now() < end {
        if Instant::now() >= next_probe {
            let _ = probe.send_to(&datagram, to);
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
    let samples: u16 = arg(args, "--samples").and_then(|s| s.parse().ok()).unwrap_or(256);
    if samples == 0 || samples > wire::MAX_SAMPLES {
        eprintln!("check: --samples must be 1 to {}", wire::MAX_SAMPLES);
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
        "streaming {total} windows of {samples} samples x 3 axes to {to} at {rate}/s ({} bytes each)",
        wire::WINDOW_HEADER_LEN + samples as usize * 3
    );

    let mut header = wire::Window {
        label: wire::CLASS_UNKNOWN,
        seq: 0,
        rate_hz: 679,
        samples,
        scale_micro: 3922,
        zero_point: -128,
        speed: 30,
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
