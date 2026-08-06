//! DISCO glue for the [`thyra_net`] IPv4 stack: pin routing, PHY
//! bring-up, the AXI-SRAM frame scratch, the shell commands (`net`,
//! `ntp`, `http`) and the `netd` background task that keeps the board
//! answering ARP and ping between commands and renews the DHCP lease
//! at half-life.
//!
//! Ownership: `NET` is one mutex over the whole interface. Commands
//! hold it for their entire exchange; `netd` takes it in short sips.
//! A command that waits seconds therefore also answers pings (its own
//! polling does that), and `netd` covers the quiet stretches.
//!
//! Known interaction, unexplained as of 2026-08-06: the M4 wedges
//! when it (re)boots while the ETH DMA is live. A cold boot is fine
//! (`net` has not run yet), a running M4 is fine alongside netd, but
//! `core restart` after `net` leaves the M4 silent until the next SoC
//! reset. Until the mechanism is found: restart the peer BEFORE
//! bringing the network up.

use thyra_kernel::prelude::*;
use thyra_kernel::sync::Mutex;

use board_current as board;
use thyra_drivers::stm32h7::{eth, gpio, rtc};
use thyra_net::{fmt_ip, DhcpEvent, Netif, Pkt, TcpStep};

/// The networking slice of AXI SRAM (top 64 KiB, 0x2407_0000..
/// 0x2408_0000; the ETH driver owns the bottom for its DMA rings and
/// buffers, ending at 0x2407_5B00). Nothing here may live in .bss:
/// the M7's DTCM is nearly full and its last bytes are the
/// boot/interrupt stack; 2.3 KiB of new statics once left it 512
/// bytes and the board fault-looped at the first tick (the linker now
/// asserts 2 KiB headroom).
///
///   0x2407_8000  RX frame scratch (1600 B)
///   0x2407_8700  TX frame scratch (700 B)
///   0x2407_A000  netd task stack  (8 KiB)
///
/// The scratch refs are created exactly once, in `link_up`.
const RX_SCRATCH: usize = 0x2407_8000;
const TX_SCRATCH: usize = 0x2407_8700;

static NET: Mutex<Option<Netif<eth::Eth>>> = Mutex::new(None);

fn now_ms() -> u32 {
    timer::ticks().wrapping_mul(10) // 100 Hz kernel tick
}

fn route_pins() {
    use core::sync::atomic::{AtomicBool, Ordering};
    static ROUTED: AtomicBool = AtomicBool::new(false);
    if ROUTED.swap(true, Ordering::AcqRel) {
        return;
    }
    for p in board::ETH_MII_PINS {
        let pin = gpio::Pin::from_ref(p);
        pin.very_high_speed(); // 25 MHz MII edges
        pin.into_alternate(p.af);
    }
    for p in [board::ETH_MDIO, board::ETH_MDC] {
        gpio::Pin::from_ref(p).into_alternate(p.af);
    }
}

/// PHY link + MAC/DMA up, no addresses yet. Returns the error text for
/// the shell on failure.
fn link_up() -> Result<(), &'static str> {
    let mut net = NET.lock();
    if net.is_some() {
        return Ok(());
    }
    route_pins();
    let mut mdio = eth::Mdio::new();
    // The PHY answers at address 1 on this board, but scanning is free.
    let mut phy = None;
    for addr in 0..32u8 {
        match mdio.read(addr, eth::PHYID1) {
            Some(0xFFFF) | Some(0x0000) | None => {}
            Some(_) => {
                phy = Some(addr);
                break;
            }
        }
    }
    let phy = phy.ok_or("no PHY on MDIO")?;
    let mut bmsr = 0;
    for _ in 0..40 {
        bmsr = mdio.read(phy, eth::BMSR).unwrap_or(0);
        if bmsr & eth::BMSR_ANEG_DONE != 0 && bmsr & eth::BMSR_LINK != 0 {
            break;
        }
        sched::sleep_ms(100);
    }
    if bmsr & eth::BMSR_LINK == 0 {
        return Err("no link (cable?)");
    }
    let common = mdio.read(phy, eth::ANAR).unwrap_or(0) & mdio.read(phy, eth::ANLPAR).unwrap_or(0);
    let speed100 = common & (3 << 7) != 0;
    let full_duplex = common & (1 << 8) != 0 || (common & (3 << 7) == 0 && common & (1 << 6) != 0);
    let mac = eth::board_mac();
    let dev = eth::Eth::up(&mac, speed100, full_duplex).ok_or("MAC DMA reset stuck")?;
    // SAFETY: fixed scratch addresses nothing else references; taken
    // exactly once (guarded by `net.is_some()` above under the lock).
    let (rx, tx) = unsafe {
        (
            &mut *(RX_SCRATCH as *mut [u8; thyra_net::RX_LEN]),
            &mut *(TX_SCRATCH as *mut [u8; thyra_net::TX_LEN]),
        )
    };
    *net = Some(Netif::new(dev, mac, rx, tx, now_ms, sched::sleep_ms));
    drop(net); // netd polls under the same lock
    spawn_netd();
    Ok(())
}

/// netd's stack, also in the AXI carve-out: DTCM has no 8 KiB to
/// spare (a `Task<8192>` static was the difference between linking
/// and "section '.bss' will not fit in region 'DTCM'").
const NETD_STACK: usize = 0x2407_A000;
const NETD_STACK_LEN: usize = 8192;

/// Spawn the attendant on first bring-up; before `net` runs there is
/// no address to answer for and no lease to renew.
fn spawn_netd() {
    use core::sync::atomic::{AtomicBool, Ordering};
    static SPAWNED: AtomicBool = AtomicBool::new(false);
    if SPAWNED.swap(true, Ordering::AcqRel) {
        return;
    }
    // SAFETY: the stack region is reserved in the carve-out map above,
    // referenced nowhere else, and lives forever.
    let r = unsafe {
        thyra_kernel::sched::spawn_raw("netd", netd_main, 0, NETD_STACK as *mut u8, NETD_STACK_LEN, 3)
    };
    if r.is_err() {
        kprintln!("netd: spawn failed (no thread slot)");
    }
}

/// The quiet-hours attendant: answers ARP/ping when no command holds
/// the interface, and renews the DHCP lease at half-life.
extern "C" fn netd_main(_: usize) {
    loop {
        sched::sleep_ms(20);
        let mut guard = NET.lock();
        let Some(n) = guard.as_mut() else {
            drop(guard);
            sched::sleep_ms(480);
            continue;
        };
        // Drain a small burst; unclaimed packets drop on the floor.
        for _ in 0..8 {
            if n.poll().is_none() {
                break;
            }
        }
        match n.dhcp_maintain() {
            Some(DhcpEvent::Renewed { lease_s }) => {
                kprintln!("netd: DHCP lease renewed, {lease_s} s");
            }
            Some(DhcpEvent::Lost) => {
                kprintln!("netd: DHCP lease expired, address dropped (run `net`)");
            }
            None => {}
        }
    }
}

/// Unix seconds to civil UTC (Howard Hinnant's civil_from_days).
fn civil(secs: u32) -> (u16, u8, u8, u8, u8, u8) {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (
        y as u16,
        m as u8,
        d as u8,
        (rem / 3600) as u8,
        (rem / 60 % 60) as u8,
        (rem % 60) as u8,
    )
}

// ---- shell commands ---------------------------------------------------------

thyra_kernel::command!("net", "net [sniff|renew]: DHCP bring-up, status, sniffer", |args| {
    match args.trim() {
        "sniff" => {
            if let Err(e) = link_up() {
                return kprintln!("net: {e}");
            }
            let mut guard = NET.lock();
            let n = guard.as_mut().unwrap();
            n.device().set_promiscuous(true);
            let (mut frames, mut shown) = (0u32, 0u32);
            let mut buf = [0u8; 1600]; // one frame, top-of-command depth only
            let deadline = now_ms().wrapping_add(5000);
            while (now_ms().wrapping_sub(deadline) as i32) < 0 {
                match n.device().recv(&mut buf) {
                    None => sched::sleep_ms(2),
                    Some(len) => {
                        frames += 1;
                        if shown < 8 && len >= 14 {
                            shown += 1;
                            kprintln!(
                                "  {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} -> {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} type {:02x}{:02x} len {len}",
                                buf[6], buf[7], buf[8], buf[9], buf[10], buf[11],
                                buf[0], buf[1], buf[2], buf[3], buf[4], buf[5],
                                buf[12], buf[13],
                            );
                        }
                    }
                }
            }
            n.device().set_promiscuous(false);
            kprintln!("sniffed 5 s: {frames} frame(s): {}", if frames > 0 { "PASS" } else { "FAIL" });
        }
        "renew" => {
            let mut guard = NET.lock();
            let Some(n) = guard.as_mut() else {
                return kprintln!("net: run `net` first");
            };
            match n.dhcp_renew() {
                Ok(lease_s) => kprintln!("lease renewed, {lease_s} s granted: PASS"),
                Err(e) => kprintln!("renew: {e}: FAIL"),
            }
        }
        "" => {
            if let Err(e) = link_up() {
                return kprintln!("net: {e}");
            }
            let mut guard = NET.lock();
            let n = guard.as_mut().unwrap();
            let mac = n.mac();
            kprintln!(
                "mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
            );
            if !n.bound() {
                let t0 = now_ms();
                match n.dhcp_acquire() {
                    Err(e) => return kprintln!("dhcp: {e}: FAIL"),
                    Ok(lease) => {
                        let ms = now_ms().wrapping_sub(t0);
                        kprintln!("dhcp: leased {lease} s in {ms} ms");
                    }
                }
            }
            kprintln!(
                "ip {} mask {} gw {} dns {}{}",
                fmt_ip(n.ip()),
                fmt_ip(n.mask()),
                fmt_ip(n.gw()),
                fmt_ip(n.dns()),
                if n.bound() { ": PASS" } else { "" },
            );
            if let Some(left) = n.lease_left_s() {
                kprintln!("lease: {left} s left (netd renews at half-life)");
            }
        }
        _ => kprintln!("usage: net [sniff|renew]"),
    }
});

thyra_kernel::command!("ntp", "ntp [server]: SNTP time, sets the RTC (UTC)", |args| {
    let host = if args.trim().is_empty() { "pool.ntp.org" } else { args.trim() };
    let mut guard = NET.lock();
    let Some(n) = guard.as_mut().filter(|n| n.bound()) else {
        return kprintln!("ntp: run `net` first");
    };
    let ip = match n.resolve(host) {
        Err(e) => return kprintln!("ntp: resolve {host}: {e}"),
        Ok(ip) => ip,
    };
    kprintln!("{host} is {}", fmt_ip(ip));
    match n.sntp(ip) {
        Err(e) => kprintln!("ntp: {e}: FAIL"),
        Ok(unix) => {
            let (y, mo, d, h, mi, s) = civil(unix);
            kprintln!("unix {unix}: {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC");
            let rtc_ok = rtc::init().is_some() && rtc::set_ymd(y, mo, d) && rtc::set_hms(h, mi, s);
            kprintln!("rtc {}: {}", if rtc_ok { "set" } else { "not set" }, if rtc_ok { "PASS" } else { "FAIL" });
        }
    }
});

thyra_kernel::command!("http", "http <host>[/path]: GET a page, print the body", |args| {
    let arg = args.trim();
    let arg = if arg.is_empty() { "example.com/" } else { arg };
    let (host, path) = match arg.find('/') {
        Some(i) => (&arg[..i], &arg[i..]),
        None => (arg, "/"),
    };
    let mut guard = NET.lock();
    let Some(n) = guard.as_mut().filter(|n| n.bound()) else {
        return kprintln!("http: run `net` first");
    };
    let ip = match n.resolve(host) {
        Err(e) => return kprintln!("http: resolve {host}: {e}"),
        Ok(ip) => ip,
    };
    kprintln!("{host} is {}, connecting :80", fmt_ip(ip));

    let mut c = match n.tcp_connect(ip, 80) {
        Err(e) => return kprintln!("http: {e}"),
        Ok(c) => c,
    };

    let mut req = [0u8; 256];
    let mut o = 0;
    for part in ["GET ", path, " HTTP/1.0\r\nHost: ", host, "\r\nConnection: close\r\n\r\n"] {
        req[o..o + part.len()].copy_from_slice(part.as_bytes());
        o += part.len();
    }
    if let Err(e) = n.tcp_send_all(&mut c, &req[..o]) {
        return kprintln!("http: {e}");
    }

    // Receive until FIN: in-order segments only, duplicates re-acked.
    let (mut total, mut printed, mut fin) = (0usize, 0usize, false);
    let deadline = now_ms().wrapping_add(15000);
    while !fin && (now_ms().wrapping_sub(deadline) as i32) < 0 {
        let Some(p) = n.poll() else {
            sched::sleep_ms(2);
            continue;
        };
        if !n.tcp_matches(&c, &p) {
            continue;
        }
        let in_order = c.in_order(&p);
        if in_order && p.payload_len > 0 {
            total += p.payload_len;
            print_paced(n, &p, &mut printed);
        }
        match n.tcp_consume(&mut c, &p) {
            TcpStep::Reset => {
                kprintln!("http: RST from server");
                break;
            }
            TcpStep::Fin => fin = true,
            _ => {}
        }
    }
    if fin {
        n.tcp_close(&mut c);
    }
    kprintln!("");
    kprintln!(
        "http: {total} byte(s) received{}, {}",
        if printed < total { " (print capped at 4 KiB)" } else { "" },
        if fin { "closed cleanly: PASS" } else { "no FIN: FAIL" }
    );
});

/// The console drops bytes under sustained load: print in paced
/// chunks, cap the dump, keep counting.
fn print_paced(n: &Netif<eth::Eth>, p: &Pkt, printed: &mut usize) {
    const CAP: usize = 4096;
    let data = n.payload(p);
    let show = data.len().min(CAP.saturating_sub(*printed));
    let mut i = 0;
    while i < show {
        let end = (i + 256).min(show);
        if let Ok(s) = core::str::from_utf8(&data[i..end]) {
            thyra_kernel::kprint!("{s}");
        }
        sched::sleep_ms(20);
        i = end;
    }
    *printed += show;
}
