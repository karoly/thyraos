//! Board glue for the [`thyra_net`] IPv4 stack: PHY bring-up, the
//! frame scratch, the shell commands (`net`, `ntp`, `http`,
//! `speedtest`) and the `netd` background task that keeps the board
//! answering ARP and ping between commands and renews the DHCP lease
//! at half-life. Everything except the [`glue`] module is
//! board-independent; the DISCO (EQOS MAC, MII) and the XMC4700
//! Relax Kit (the older Synopsys MAC, RMII) both plug in there.
//!
//! Ownership: `NET` is one mutex over the whole interface. Commands
//! hold it for their entire exchange; `netd` takes it in short sips.
//! A command that waits seconds therefore also answers pings (its own
//! polling does that), and `netd` covers the quiet stretches.
//!
//! History: bringing this stack up once "wedged the M4" on the H745.
//! The real mechanism was nothing in here: routing PA1 as ETH_RX_CLK
//! fed a 25 MHz clock into EXTI line 1, which doubled as the M4's
//! doorbell interrupt, and the storm starved that core. The doorbells
//! live on HSEM notifications now (see the platform mains).

use thyra_kernel::prelude::*;
use thyra_kernel::sync::Mutex;

use board_current as board;
use thyra_drivers::phy;
use thyra_net::{fmt_ip, DhcpEvent, Netif, Pkt, TcpStep};

/// What differs per board: pad routing, the MDIO bus and MAC device
/// types, the MAC address source, and whether an RTC is wired.
#[cfg(feature = "eth-stm32h7")]
mod glue {
    use board_current as board;
    use thyra_drivers::stm32h7::{eth, gpio, rtc};

    pub use eth::board_mac;
    pub use eth::RAM_CLAIM;
    pub type Dev = eth::Eth;

    /// Route the pads once and power the MAC's bus clocks; returns
    /// the station-management bus.
    pub fn mdio_up() -> eth::Mdio {
        use core::sync::atomic::{AtomicBool, Ordering};
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            for p in board::ETH_MII_PINS {
                let pin = gpio::Pin::from_ref(p);
                pin.very_high_speed(); // 25 MHz MII edges
                pin.into_alternate(p.af);
            }
            for p in [board::ETH_MDIO, board::ETH_MDC] {
                gpio::Pin::from_ref(p).into_alternate(p.af);
            }
        }
        eth::Mdio::new()
    }

    pub fn dev_up(mac: &[u8; 6], speed100: bool, full_duplex: bool) -> Option<Dev> {
        eth::Eth::up(&board::ETH_SRAM, mac, speed100, full_duplex)
    }

    /// The H7's RTC is driven: set it, report success.
    pub fn rtc_set(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> Option<bool> {
        Some(rtc::init().is_some() && rtc::set_ymd(y, mo, d) && rtc::set_hms(h, mi, s))
    }
}

#[cfg(feature = "eth-xmc4")]
mod glue {
    use board_current as board;
    use thyra_drivers::xmc4::{eth, gpio};

    pub use eth::board_mac;
    pub use eth::RAM_CLAIM;
    pub type Dev = eth::Eth;

    /// Route the ETH0_CON input muxes and the pads (port control
    /// before module enable, the vendor's order), then ungate the
    /// MAC. RX pads are plain inputs (two of them on the analog port
    /// P15, where `into_input` also lifts PDISC); TX pads get the
    /// strong-medium pad class the 50 MHz RMII timing needs; MDIO is
    /// the MAC's own via hardware control (HW0).
    pub fn mdio_up() -> eth::Mdio {
        use core::sync::atomic::{AtomicBool, Ordering};
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            eth::rmii_route(&eth::RmiiSources {
                rxd0: board::ETH_RXD0_SOURCE,
                rxd1: board::ETH_RXD1_SOURCE,
                rxer: board::ETH_RXER_SOURCE,
                clk_rmii: board::ETH_CLK_RMII_SOURCE,
                crs_dv: board::ETH_CRS_DV_SOURCE,
                mdio: board::ETH_MDIO_SOURCE,
            });
            for p in board::ETH_RX_PINS {
                gpio::Pin::from_ref(p).into_input(false);
            }
            for p in board::ETH_TX_PINS.iter().chain(&[board::ETH_MDC]) {
                let pin = gpio::Pin::from_ref(*p);
                pin.output_strength(1); // strong, medium edge
                pin.set_mode(gpio::Mode::Alt(p.af));
            }
            let mdio = gpio::Pin::from_ref(board::ETH_MDIO);
            mdio.output_strength(0); // strong, sharp edge
            mdio.hardware_control();
        }
        // The MDC divider wants the real clock; the calibration task
        // publishes it a couple of seconds after boot. Until then
        // assume the PLL target: at either true rate that choice
        // keeps MDC inside the IEEE ceiling.
        let hz = match thyra_kernel::measure_cpu_hz() {
            0 => 144_000_000,
            h => h,
        };
        eth::Mdio::new(hz)
    }

    pub fn dev_up(mac: &[u8; 6], speed100: bool, full_duplex: bool) -> Option<Dev> {
        eth::Eth::up(&board::ETH_SRAM, mac, speed100, full_duplex)
    }

    /// No settable RTC wired on this board yet.
    pub fn rtc_set(_y: u16, _mo: u8, _d: u8, _h: u8, _mi: u8, _s: u8) -> Option<bool> {
        None
    }
}

/// Layout within the board tree's ETH_SRAM region: the driver claims
/// its first bytes (`RAM_CLAIM`, 32 KiB on both MACs) for DMA rings
/// and buffers, the platform takes the rest. Nothing here may live in
/// .bss: on the H745 the M7's DTCM is nearly full and its last bytes
/// are the boot/interrupt stack; 2.3 KiB of new statics once left it
/// 512 bytes and the board fault-looped at the first tick (the linker
/// now asserts 2 KiB headroom).
///
///   +0x8000  RX frame scratch (1600 B)
///   +0x8700  TX frame scratch (1600 B)
///   +0xA000  netd task stack  (8 KiB)
///
/// The scratch refs are created exactly once, in `link_up`.
const RX_SCRATCH: usize = board::ETH_SRAM.base + 0x8000;
const TX_SCRATCH: usize = board::ETH_SRAM.base + 0x8700;
const NETD_STACK_OFF: usize = 0xA000;

// The platform carve-out starts where the driver's claim ends: if a
// future RX_COUNT/BUF_LEN bump grows the driver's DMA region past
// 0x8000, these scratch buffers would silently overlap live DMA
// memory. Pin it at compile time instead of by comment agreement.
const _: () = assert!(
    RX_SCRATCH - board::ETH_SRAM.base >= glue::RAM_CLAIM,
    "ETH_SRAM: platform scratch overlaps the driver's DMA claim"
);
const _: () = assert!(
    board::ETH_SRAM.base + NETD_STACK_OFF + NETD_STACK_LEN
        <= board::ETH_SRAM.base + board::ETH_SRAM.len,
    "ETH_SRAM: netd stack runs past the region"
);

static NET: Mutex<Option<Netif<glue::Dev>>> = Mutex::new(None);

fn now_ms() -> u32 {
    timer::ticks().wrapping_mul(10) // 100 Hz kernel tick
}

/// PHY link + MAC/DMA up, no addresses yet. Returns the error text for
/// the shell on failure.
fn link_up() -> Result<(), &'static str> {
    let mut net = NET.lock();
    if net.is_some() {
        return Ok(());
    }
    let mut mdio = glue::mdio_up();
    let addr = phy::find(&mut mdio, board::ETH_PHY_ADDR).ok_or("no PHY on MDIO")?;
    let mut bmsr = 0;
    for _ in 0..40 {
        bmsr = phy::bmsr(&mut mdio, addr);
        if bmsr & phy::BMSR_ANEG_DONE != 0 && bmsr & phy::BMSR_LINK != 0 {
            break;
        }
        sched::sleep_ms(100);
    }
    if bmsr & phy::BMSR_LINK == 0 {
        return Err("no link (cable?)");
    }
    let (speed100, full_duplex) = phy::negotiated(&mut mdio, addr);
    let mac = glue::board_mac();
    let dev = glue::dev_up(&mac, speed100, full_duplex).ok_or("MAC DMA reset stuck")?;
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

/// netd's stack, also inside ETH_SRAM: DTCM has no 8 KiB to spare (a
/// `Task<8192>` static was the difference between linking and
/// "section '.bss' will not fit in region 'DTCM'").
const NETD_STACK: usize = board::ETH_SRAM.base + NETD_STACK_OFF;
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
        thyra_kernel::sched::spawn_raw("netd", netd_main, 0, NETD_STACK as *mut u8, NETD_STACK_LEN, 3, 0)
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
            kprintln!("unix {unix}: {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC: PASS");
            match glue::rtc_set(y, mo, d, h, mi, s) {
                None => {} // no RTC wired on this board
                Some(ok) => kprintln!(
                    "rtc {}: {}",
                    if ok { "set" } else { "not set" },
                    if ok { "PASS" } else { "FAIL" }
                ),
            }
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

// ---- speedtest --------------------------------------------------------------
// UDP throughput against tools/speedtest-peer.py: 3 s of upload blast
// (the peer counts), then 3 s of download flood (we count, the peer
// reports what it sent). Fixed ports: control 9900, upload sink 9901
// on the peer, download data to our 9902.

const SPEED_CTL_PORT: u16 = 9900;
const SPEED_SINK_PORT: u16 = 9901;
const SPEED_DATA_PORT: u16 = 9902;
const SPEED_TCP_PORT: u16 = 9904;
const SPEED_MS: u32 = 3000;
const SPEED_PAYLOAD: usize = 1400;

/// Leading unsigned decimal in `b`, with the rest of the slice.
fn take_u32(b: &[u8]) -> (u32, &[u8]) {
    let mut v = 0u32;
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        v = v.wrapping_mul(10).wrapping_add((b[i] - b'0') as u32);
        i += 1;
    }
    while i < b.len() && b[i] == b' ' {
        i += 1;
    }
    (v, &b[i..])
}

/// One control request to the peer; returns up to 63 payload bytes of
/// the first reply starting with `want`.
fn speed_ctl(
    n: &mut Netif<glue::Dev>,
    peer: thyra_net::Ip,
    msg: &[u8],
    want: &[u8],
    wait_ms: u32,
) -> Option<([u8; 63], usize)> {
    for _ in 0..3 {
        if !n.send_udp(peer, SPEED_CTL_PORT, SPEED_CTL_PORT, msg) {
            continue;
        }
        let deadline = now_ms().wrapping_add(wait_ms);
        while (now_ms().wrapping_sub(deadline) as i32) < 0 {
            let Some(p) = n.poll() else {
                sched::sleep_ms(2);
                continue;
            };
            if p.proto != 17 || p.src_ip != peer || p.dst_port != SPEED_CTL_PORT {
                continue;
            }
            let d = n.payload(&p);
            if d.starts_with(want) {
                let mut out = [0u8; 63];
                let len = d.len().min(63);
                out[..len].copy_from_slice(&d[..len]);
                return Some((out, len));
            }
        }
    }
    None
}

fn kbps(bytes: u32, ms: u32) -> u32 {
    ((bytes as u64) * 8 / ms.max(1) as u64) as u32
}

fn print_rate(dir: &str, bytes: u32, ms: u32, got: u32, sent: u32) {
    let k = kbps(bytes, ms);
    let loss_pm = if sent > 0 { ((sent - got.min(sent)) as u64 * 1000 / sent as u64) as u32 } else { 0 };
    kprintln!(
        "{dir}: {got}/{sent} packets, {bytes} bytes in {ms} ms: {}.{:02} Mb/s, loss {}.{}%",
        k / 1000,
        k % 1000 / 10,
        loss_pm / 10,
        loss_pm % 10,
    );
}

thyra_kernel::command!("speedtest", "speedtest [peer-ip]: UDP up+down vs tools/speedtest-peer.py", |args| {
    let want = thyra_net::parse_ip(args.trim());
    let mut guard = NET.lock();
    let Some(n) = guard.as_mut().filter(|n| n.bound()) else {
        return kprintln!("speedtest: run `net` first");
    };

    // The peer speaks first (HELLO): its firewall then treats our
    // whole conversation as replies to flows it opened. The frame
    // also hands us its MAC (gleaned) and its address.
    kprintln!("waiting for the peer's HELLO (tools/speedtest-peer.py <board-ip>)...");
    let hello_deadline = now_ms().wrapping_add(15000);
    let peer = loop {
        if thyra_kernel::timer::reached(now_ms(), hello_deadline) {
            return kprintln!("speedtest: no HELLO within 15 s");
        }
        let Some(p) = n.poll() else {
            sched::sleep_ms(2);
            continue;
        };
        if p.proto == 17
            && p.dst_port == SPEED_CTL_PORT
            && n.payload(&p).starts_with(b"HELLO")
            && want.map_or(true, |ip| ip == p.src_ip)
        {
            break p.src_ip;
        }
    };
    n.send_udp(peer, SPEED_CTL_PORT, SPEED_CTL_PORT, b"READY");
    kprintln!("peer is {}", fmt_ip(peer));

    // ---- upload: we blast, the peer counts ----
    if speed_ctl(n, peer, b"TXRESET", b"OK", 1000).is_none() {
        return kprintln!("speedtest: peer not answering on {}:{SPEED_CTL_PORT}", fmt_ip(peer));
    }
    let payload = [0xA5u8; SPEED_PAYLOAD];
    let t0 = now_ms();
    let (mut sent, mut stalls) = (0u32, 0u32);
    while (now_ms().wrapping_sub(t0.wrapping_add(SPEED_MS)) as i32) < 0 {
        if n.send_udp(peer, SPEED_SINK_PORT, SPEED_DATA_PORT, &payload) {
            sent += 1;
        } else {
            stalls += 1; // TX ring full: drain a frame and retry
            n.poll();
        }
    }
    let up_ms = now_ms().wrapping_sub(t0).max(1);
    // Let the path drain: a three-second flood leaves seconds of
    // bufferbloat between here and a wireless peer.
    sched::sleep_ms(800);
    match speed_ctl(n, peer, b"TXSTAT", b"STAT ", 2500) {
        None => kprintln!("up: sent {sent}, but no STAT reply from the peer"),
        Some((buf, len)) => {
            let (got, rest) = take_u32(&buf[5..len]);
            let (bytes, _) = take_u32(rest);
            print_rate("up", bytes, up_ms, got, sent);
            if stalls > 0 {
                kprintln!("  ({stalls} TX-ring stalls)");
            }
        }
    }

    // ---- download: the peer pushes a TCP stream at us ----
    // UDP was tried first and the LAN itself vetoed it: sustained
    // wireless-to-wired UDP dies after a handful of packets (the
    // board's raw sniffer proved the frames never reach the wire),
    // while the reverse direction runs near line rate. TCP passes.
    n.send_udp(peer, SPEED_CTL_PORT, SPEED_CTL_PORT, b"TCPDOWN");
    let mut c = match n.tcp_accept(SPEED_TCP_PORT, 8000) {
        Err(e) => return kprintln!("down: {e}"),
        Ok(c) => c,
    };
    let (mut segs, mut bytes) = (0u32, 0u32);
    let mut first: Option<u32> = None;
    let mut last = now_ms();
    let deadline = now_ms().wrapping_add(SPEED_MS + 12000);
    while (now_ms().wrapping_sub(deadline) as i32) < 0 {
        let Some(p) = n.poll() else {
            if now_ms().wrapping_sub(last) > 2000 {
                break;
            }
            core::hint::spin_loop();
            continue;
        };
        if !n.tcp_matches(&c, &p) {
            continue;
        }
        last = now_ms();
        if c.in_order(&p) && p.payload_len > 0 {
            first.get_or_insert(now_ms());
            segs += 1;
            bytes += p.payload_len as u32;
        }
        match n.tcp_consume(&mut c, &p) {
            TcpStep::Reset => break,
            TcpStep::Fin => break,
            _ => {}
        }
    }
    n.tcp_close(&mut c);
    match first {
        None => kprintln!("down: connected, but no data arrived"),
        Some(t_first) => {
            let dn_ms = last.wrapping_sub(t_first).max(1);
            print_rate("down (tcp)", bytes, dn_ms, segs, segs);
        }
    }
});

/// The console drops bytes under sustained load: print in paced
/// chunks, cap the dump, keep counting.
fn print_paced(n: &Netif<glue::Dev>, p: &Pkt, printed: &mut usize) {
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
