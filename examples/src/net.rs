//! A deliberately small IPv4 stack over the DISCO's ethernet: ARP,
//! ICMP echo, UDP (DHCP, DNS, SNTP) and a single-connection TCP
//! client, everything polled from the calling shell command. No
//! background task owns the wire; while a command waits for its own
//! packet it answers ARP requests and pings, and between commands the
//! board is simply silent (peers re-ARP us when they need us, which
//! happens while we are polling for their data).
//!
//! The frame scratch (one RX, one TX) lives at fixed AXI-SRAM
//! addresses, on neither the stack nor .bss; both homes failed on
//! silicon first. The shell task's 8 KiB stack could not hold nested
//! 1.6 KiB frame buffers in a debug build (MPU guard fault), and DTCM
//! has no room left for statics this size (see RX_SCRATCH).
//!
//! Shell surface: `net` (DHCP bring-up + status), `net sniff` (raw
//! frame proof), `ntp` (SNTP time, sets the RTC), `http` (GET a page).

use thyra_kernel::prelude::*;
use thyra_kernel::sync::Mutex;

use board_current as board;
use thyra_drivers::stm32h7::{eth, gpio, rtc};

type Ip = [u8; 4];

const BCAST_MAC: [u8; 6] = [0xFF; 6];
const BCAST_IP: Ip = [255, 255, 255, 255];

const ET_IP: u16 = 0x0800;
const ET_ARP: u16 = 0x0806;

const RX_LEN: usize = 1600;
const TX_LEN: usize = 700;

/// Frame scratch, parked in the free tail of the AXI-SRAM slice the
/// ETH driver carves out (its rings/buffers end well below; see
/// eth.rs). NOT in .bss on purpose: the M7's DTCM is nearly full and
/// the boot/interrupt stack lives in its last bytes; 2.3 KiB of new
/// statics once left it 512 bytes and the board fault-looped at the
/// first tick. Single user (the shell task, under NET's lock), so the
/// static-mut style aliasing here stays tame: no two `_mut` refs live
/// at once.
const RX_SCRATCH: usize = 0x2407_8000;
const TX_SCRATCH: usize = 0x2407_8700;

fn rx_mut() -> &'static mut [u8; RX_LEN] {
    unsafe { &mut *(RX_SCRATCH as *mut _) }
}

fn rx_ref() -> &'static [u8; RX_LEN] {
    unsafe { &*(RX_SCRATCH as *const _) }
}

fn tx_mut() -> &'static mut [u8; TX_LEN] {
    unsafe { &mut *(TX_SCRATCH as *mut _) }
}

struct NetState {
    eth: eth::Eth,
    mac: [u8; 6],
    ip: Ip,
    mask: Ip,
    gw: Ip,
    dns: Ip,
    speed100: bool,
    full_duplex: bool,
    ip_id: u16,
    arp: [([u8; 4], [u8; 6]); 4],
    arp_n: usize,
}

static NET: Mutex<Option<NetState>> = Mutex::new(None);

// ---- byte helpers ----------------------------------------------------------

fn be16(b: &[u8]) -> u16 {
    (b[0] as u16) << 8 | b[1] as u16
}

fn be32(b: &[u8]) -> u32 {
    (b[0] as u32) << 24 | (b[1] as u32) << 16 | (b[2] as u32) << 8 | b[3] as u32
}

fn put16(b: &mut [u8], v: u16) {
    b[0] = (v >> 8) as u8;
    b[1] = v as u8;
}

fn put32(b: &mut [u8], v: u32) {
    b[0] = (v >> 24) as u8;
    b[1] = (v >> 16) as u8;
    b[2] = (v >> 8) as u8;
    b[3] = v as u8;
}

/// Internet ones-complement checksum, seeded so a pseudo-header sum
/// can be folded in first.
fn checksum(data: &[u8], seed: u32) -> u16 {
    let mut sum = seed;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += be16(&data[i..]) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn fmt_ip(ip: Ip) -> impl core::fmt::Display {
    struct D(Ip);
    impl core::fmt::Display for D {
        fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
            write!(f, "{}.{}.{}.{}", self.0[0], self.0[1], self.0[2], self.0[3])
        }
    }
    D(ip)
}

fn parse_ip(s: &str) -> Option<Ip> {
    let mut it = s.split('.');
    let mut ip = [0u8; 4];
    for slot in ip.iter_mut() {
        *slot = it.next()?.parse().ok()?;
    }
    it.next().is_none().then_some(ip)
}

fn same_subnet(a: Ip, b: Ip, mask: Ip) -> bool {
    (0..4).all(|i| a[i] & mask[i] == b[i] & mask[i])
}

fn now_ms() -> u32 {
    timer::ticks().wrapping_mul(10) // 100 Hz kernel tick
}

fn before(deadline: u32) -> bool {
    (now_ms().wrapping_sub(deadline) as i32) < 0
}

// ---- one polled packet ------------------------------------------------------

/// What a received frame meant to the caller currently waiting; the
/// payload sits at `payload_off` inside the RX scratch (`rx_ref()`).
struct Pkt {
    proto: u8, // 17 udp, 6 tcp
    src_ip: Ip,
    src_port: u16,
    dst_port: u16,
    payload_off: usize,
    payload_len: usize,
    tcp_flags: u8,
    tcp_seq: u32,
    tcp_ack: u32,
}

impl NetState {
    fn send_frame(&mut self, len: usize) -> bool {
        self.eth.send(&tx_mut()[..len])
    }

    /// Pull one frame into the RX scratch; ARP and ICMP echo are answered
    /// right here, UDP and TCP for us come back for the caller. None
    /// means the ring was empty or the frame was noise.
    fn poll_one(&mut self) -> Option<Pkt> {
        let n = self.eth.recv(rx_mut())?;
        if n < 14 {
            return None;
        }
        match be16(&rx_ref()[12..]) {
            ET_ARP if n >= 42 => {
                let f = rx_ref();
                let op = be16(&f[20..]);
                let sender_mac: [u8; 6] = f[22..28].try_into().unwrap();
                let sender_ip: Ip = f[28..32].try_into().unwrap();
                let target_ip: Ip = f[38..42].try_into().unwrap();
                if sender_ip != [0, 0, 0, 0] {
                    self.arp_learn(sender_ip, sender_mac);
                }
                if op == 1 && target_ip == self.ip && self.ip != [0, 0, 0, 0] {
                    let reply = self.arp_frame(2, sender_mac, sender_ip);
                    self.eth.send(&reply);
                }
                None
            }
            ET_IP if n >= 34 => {
                let f = rx_ref();
                let ihl = ((f[14] & 0xF) as usize) * 4;
                if f[14] >> 4 != 4 || n < 14 + ihl + 6 {
                    return None;
                }
                let proto = f[23];
                let src_ip: Ip = f[26..30].try_into().unwrap();
                let dst_ip: Ip = f[30..34].try_into().unwrap();
                if dst_ip != self.ip && dst_ip != BCAST_IP {
                    return None;
                }
                let total = (be16(&f[16..]) as usize).min(n - 14);
                let l4 = 14 + ihl;
                let l4len = total.saturating_sub(ihl);
                match proto {
                    1 if l4len >= 8 && f[l4] == 8 => {
                        self.icmp_echo_reply(src_ip, l4, l4len);
                        None
                    }
                    17 if l4len >= 8 => {
                        let ulen = (be16(&f[l4 + 4..]) as usize).clamp(8, l4len);
                        Some(Pkt {
                            proto,
                            src_ip,
                            src_port: be16(&f[l4..]),
                            dst_port: be16(&f[l4 + 2..]),
                            payload_off: l4 + 8,
                            payload_len: ulen - 8,
                            tcp_flags: 0,
                            tcp_seq: 0,
                            tcp_ack: 0,
                        })
                    }
                    6 if l4len >= 20 => {
                        let doff = ((f[l4 + 12] >> 4) as usize) * 4;
                        if l4len < doff {
                            return None;
                        }
                        Some(Pkt {
                            proto,
                            src_ip,
                            src_port: be16(&f[l4..]),
                            dst_port: be16(&f[l4 + 2..]),
                            payload_off: l4 + doff,
                            payload_len: l4len - doff,
                            tcp_flags: f[l4 + 13],
                            tcp_seq: be32(&f[l4 + 4..]),
                            tcp_ack: be32(&f[l4 + 8..]),
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn arp_learn(&mut self, ip: Ip, mac: [u8; 6]) {
        if let Some(e) = self.arp.iter_mut().find(|e| e.0 == ip) {
            e.1 = mac;
            return;
        }
        self.arp[self.arp_n % 4] = (ip, mac);
        self.arp_n += 1;
    }

    fn arp_frame(&self, op: u16, tmac: [u8; 6], tip: Ip) -> [u8; 42] {
        let mut f = [0u8; 42];
        f[0..6].copy_from_slice(&if op == 1 { BCAST_MAC } else { tmac });
        f[6..12].copy_from_slice(&self.mac);
        put16(&mut f[12..], ET_ARP);
        put16(&mut f[14..], 1); // ethernet
        put16(&mut f[16..], ET_IP);
        f[18] = 6;
        f[19] = 4;
        put16(&mut f[20..], op);
        f[22..28].copy_from_slice(&self.mac);
        f[28..32].copy_from_slice(&self.ip);
        if op == 2 {
            f[32..38].copy_from_slice(&tmac);
        }
        f[38..42].copy_from_slice(&tip);
        f
    }

    /// MAC for an IP: subnet neighbours directly, everyone else via
    /// the gateway. Sends ARP requests and pumps replies on a miss.
    fn resolve_mac(&mut self, dst: Ip) -> Option<[u8; 6]> {
        if dst == BCAST_IP {
            return Some(BCAST_MAC);
        }
        let hop = if self.gw != [0, 0, 0, 0] && !same_subnet(dst, self.ip, self.mask) {
            self.gw
        } else {
            dst
        };
        if let Some(e) = self.arp.iter().find(|e| e.0 == hop) {
            return Some(e.1);
        }
        for _ in 0..3 {
            let req = self.arp_frame(1, BCAST_MAC, hop);
            self.eth.send(&req);
            let deadline = now_ms().wrapping_add(500);
            while before(deadline) {
                self.poll_one();
                if let Some(e) = self.arp.iter().find(|e| e.0 == hop) {
                    return Some(e.1);
                }
                sched::sleep_ms(2);
            }
        }
        None
    }

    /// Mirror an echo request sitting in `rx` back at its sender.
    fn icmp_echo_reply(&mut self, dst: Ip, l4: usize, l4len: usize) {
        let Some(dmac) = self.arp.iter().find(|e| e.0 == dst).map(|e| e.1) else {
            return; // they just talked to us; nearly always cached
        };
        let len = l4len.min(TX_LEN - 34);
        {
            let tx = tx_mut();
            tx[34..34 + len].copy_from_slice(&rx_ref()[l4..l4 + len]);
            tx[34] = 0; // echo reply
            put16(&mut tx[36..], 0);
            let ck = checksum(&tx[34..34 + len], 0);
            put16(&mut tx[36..], ck);
        }
        let total = self.fill_ip(dmac, dst, 1, len);
        self.send_frame(total);
    }

    /// Ethernet + IPv4 headers around an L4 payload already placed in
    /// `tx` at offset 34. Returns the frame length.
    fn fill_ip(&mut self, dmac: [u8; 6], dst: Ip, proto: u8, l4len: usize) -> usize {
        self.ip_id = self.ip_id.wrapping_add(1);
        let ip_id = self.ip_id;
        let (our_ip, our_mac) = (self.ip, self.mac);
        let f = tx_mut();
        f[0..6].copy_from_slice(&dmac);
        f[6..12].copy_from_slice(&our_mac);
        put16(&mut f[12..], ET_IP);
        f[14] = 0x45;
        f[15] = 0;
        put16(&mut f[16..], 20 + l4len as u16);
        put16(&mut f[18..], ip_id);
        put16(&mut f[20..], 0x4000); // DF
        f[22] = 64;
        f[23] = proto;
        put16(&mut f[24..], 0);
        f[26..30].copy_from_slice(&our_ip);
        f[30..34].copy_from_slice(&dst);
        let ck = checksum(&f[14..34], 0);
        put16(&mut f[24..], ck);
        34 + l4len
    }

    /// UDP with checksum 0 (legitimate over IPv4) to keep frames easy
    /// to assemble.
    fn send_udp(&mut self, dst: Ip, dst_port: u16, src_port: u16, payload: &[u8]) -> bool {
        if payload.len() > TX_LEN - 42 {
            return false;
        }
        let Some(dmac) = self.resolve_mac(dst) else {
            return false;
        };
        {
            let tx = tx_mut();
            put16(&mut tx[34..], src_port);
            put16(&mut tx[36..], dst_port);
            put16(&mut tx[38..], 8 + payload.len() as u16);
            put16(&mut tx[40..], 0);
            tx[42..42 + payload.len()].copy_from_slice(payload);
        }
        let total = self.fill_ip(dmac, dst, 17, 8 + payload.len());
        self.send_frame(total)
    }
}

// ---- link + DHCP bring-up ---------------------------------------------------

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
    *net = Some(NetState {
        eth: dev,
        mac,
        ip: [0; 4],
        mask: [0; 4],
        gw: [0; 4],
        dns: [0; 4],
        speed100,
        full_duplex,
        ip_id: timer::ticks() as u16,
        arp: [([0; 4], [0; 6]); 4],
        arp_n: 0,
    });
    Ok(())
}

/// One DHCP request/reply leg: send message `msg_type`, wait for a
/// reply of a type in `want`, return (yiaddr, server, mask, gw, dns,
/// lease).
fn dhcp_leg(
    n: &mut NetState,
    xid: u32,
    msg_type: u8,
    req_ip: Ip,
    server: Ip,
    want: &[u8],
) -> Option<(Ip, Ip, Ip, Ip, Ip, u32)> {
    let mut p = [0u8; 300];
    p[0] = 1; // BOOTREQUEST
    p[1] = 1; // ethernet
    p[2] = 6;
    put32(&mut p[4..], xid);
    put16(&mut p[10..], 0x8000); // please broadcast the reply
    p[28..34].copy_from_slice(&n.mac);
    put32(&mut p[236..], 0x63825363); // magic cookie
    let mut o = 240;
    p[o] = 53;
    p[o + 1] = 1;
    p[o + 2] = msg_type;
    o += 3;
    if req_ip != [0, 0, 0, 0] {
        p[o] = 50;
        p[o + 1] = 4;
        p[o + 2..o + 6].copy_from_slice(&req_ip);
        o += 6;
    }
    if server != [0, 0, 0, 0] {
        p[o] = 54;
        p[o + 1] = 4;
        p[o + 2..o + 6].copy_from_slice(&server);
        o += 6;
    }
    p[o..o + 6].copy_from_slice(&[55, 4, 1, 3, 6, 51]);
    o += 6;
    p[o] = 255;
    o += 1;

    for _ in 0..3 {
        if !n.send_udp(BCAST_IP, 67, 68, &p[..o]) {
            return None;
        }
        let deadline = now_ms().wrapping_add(3000);
        while before(deadline) {
            let Some(pkt) = n.poll_one() else {
                sched::sleep_ms(2);
                continue;
            };
            let d = &rx_ref()[pkt.payload_off..pkt.payload_off + pkt.payload_len];
            if pkt.proto == 17
                && pkt.dst_port == 68
                && d.len() >= 244
                && d[0] == 2
                && be32(&d[4..]) == xid
                && be32(&d[236..]) == 0x63825363
            {
                let yiaddr: Ip = d[16..20].try_into().unwrap();
                let (mut mtype, mut sid, mut mask, mut gw, mut dns, mut lease) =
                    (0u8, [0u8; 4], [0u8; 4], [0u8; 4], [0u8; 4], 0u32);
                let mut i = 240;
                while i + 1 < d.len() && d[i] != 255 {
                    let (op, l) = (d[i], d[i + 1] as usize);
                    if op == 0 {
                        i += 1;
                        continue;
                    }
                    if i + 2 + l > d.len() {
                        break;
                    }
                    let v = &d[i + 2..i + 2 + l];
                    match op {
                        53 if l >= 1 => mtype = v[0],
                        54 if l >= 4 => sid = v[..4].try_into().unwrap(),
                        1 if l >= 4 => mask = v[..4].try_into().unwrap(),
                        3 if l >= 4 => gw = v[..4].try_into().unwrap(),
                        6 if l >= 4 => dns = v[..4].try_into().unwrap(),
                        51 if l >= 4 => lease = be32(v),
                        _ => {}
                    }
                    i += 2 + l;
                }
                if want.contains(&mtype) {
                    return Some((yiaddr, sid, mask, gw, dns, lease));
                }
            }
        }
    }
    None
}

fn dhcp_up() -> Result<(Ip, Ip, Ip, Ip, u32), &'static str> {
    let mut guard = NET.lock();
    let n = guard.as_mut().ok_or("link is down")?;
    if n.ip != [0, 0, 0, 0] {
        return Ok((n.ip, n.mask, n.gw, n.dns, 0));
    }
    let xid = 0x7A00_0000 | (timer::ticks() & 0xFF_FFFF);
    let (offer_ip, sid, ..) =
        dhcp_leg(n, xid, 1, [0; 4], [0; 4], &[2]).ok_or("no DHCP offer")?;
    let (ip, _, mask, gw, dns, lease) =
        dhcp_leg(n, xid, 3, offer_ip, sid, &[5]).ok_or("no DHCP ack")?;
    n.ip = ip;
    n.mask = mask;
    n.gw = gw;
    n.dns = dns;
    Ok((ip, mask, gw, dns, lease))
}

// ---- DNS + SNTP -------------------------------------------------------------

fn ephemeral_port() -> u16 {
    49152 | (timer::ticks() as u16 & 0x3FFF)
}

/// A-record lookup via the DHCP-supplied resolver. Dotted quads skip
/// the network entirely.
fn resolve(name: &str) -> Result<Ip, &'static str> {
    if let Some(ip) = parse_ip(name) {
        return Ok(ip);
    }
    let mut guard = NET.lock();
    let n = guard.as_mut().ok_or("net is down (run `net`)")?;
    if n.dns == [0, 0, 0, 0] {
        return Err("no DNS server from DHCP");
    }
    let mut q = [0u8; 300];
    let id = timer::ticks() as u16;
    put16(&mut q[0..], id);
    put16(&mut q[2..], 0x0100); // RD
    put16(&mut q[4..], 1);
    let mut o = 12;
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 || o + label.len() + 1 > 250 {
            return Err("bad host name");
        }
        q[o] = label.len() as u8;
        q[o + 1..o + 1 + label.len()].copy_from_slice(label.as_bytes());
        o += 1 + label.len();
    }
    q[o] = 0;
    o += 1;
    put16(&mut q[o..], 1); // A
    put16(&mut q[o + 2..], 1); // IN
    o += 4;

    let sport = ephemeral_port();
    let dns_ip = n.dns;
    for _ in 0..3 {
        if !n.send_udp(dns_ip, 53, sport, &q[..o]) {
            return Err("DNS send failed (ARP?)");
        }
        let deadline = now_ms().wrapping_add(3000);
        while before(deadline) {
            let Some(pkt) = n.poll_one() else {
                sched::sleep_ms(2);
                continue;
            };
            let d = &rx_ref()[pkt.payload_off..pkt.payload_off + pkt.payload_len];
            if pkt.proto == 17 && pkt.src_ip == dns_ip && pkt.dst_port == sport && d.len() > 12 && be16(d) == id {
                let (qd, an) = (be16(&d[4..]), be16(&d[6..]));
                let mut i = 12;
                for _ in 0..qd {
                    while i < d.len() && d[i] != 0 {
                        i += 1 + d[i] as usize;
                    }
                    i += 5;
                }
                for _ in 0..an {
                    if i >= d.len() {
                        break;
                    }
                    // Name: compression pointer or inline labels.
                    if d[i] & 0xC0 == 0xC0 {
                        i += 2;
                    } else {
                        while i < d.len() && d[i] != 0 {
                            i += 1 + d[i] as usize;
                        }
                        i += 1;
                    }
                    if i + 10 > d.len() {
                        break;
                    }
                    let (rtype, rdlen) = (be16(&d[i..]), be16(&d[i + 8..]) as usize);
                    i += 10;
                    if rtype == 1 && rdlen == 4 && i + 4 <= d.len() {
                        return Ok(d[i..i + 4].try_into().unwrap());
                    }
                    i += rdlen;
                }
                return Err("no A record in answer");
            }
        }
    }
    Err("DNS timeout")
}

/// SNTP: one request, the server's transmit timestamp, as unix time.
fn sntp(server: Ip) -> Result<u32, &'static str> {
    let mut guard = NET.lock();
    let n = guard.as_mut().ok_or("net is down (run `net`)")?;
    let mut p = [0u8; 48];
    p[0] = 0x23; // LI 0, version 4, client
    let sport = ephemeral_port();
    for _ in 0..3 {
        if !n.send_udp(server, 123, sport, &p) {
            return Err("NTP send failed (ARP?)");
        }
        let deadline = now_ms().wrapping_add(3000);
        while before(deadline) {
            let Some(pkt) = n.poll_one() else {
                sched::sleep_ms(2);
                continue;
            };
            let d = &rx_ref()[pkt.payload_off..pkt.payload_off + pkt.payload_len];
            if pkt.proto == 17 && pkt.src_ip == server && pkt.dst_port == sport && d.len() >= 48 {
                let secs1900 = be32(&d[40..]);
                // 1900 -> 1970 epoch shift.
                return Ok(secs1900.wrapping_sub(2_208_988_800));
            }
        }
    }
    Err("NTP timeout")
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

// ---- TCP client -------------------------------------------------------------

const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const PSH: u8 = 0x08;
const ACK: u8 = 0x10;

struct Tcp {
    dst: Ip,
    dmac: [u8; 6],
    sport: u16,
    dport: u16,
    snd_nxt: u32,
    rcv_nxt: u32,
}

const TCP_WIN: u16 = 2920;

impl NetState {
    fn tcp_seg(&mut self, c: &mut Tcp, flags: u8, payload: &[u8], mss_opt: bool) -> bool {
        let optlen = if mss_opt { 4 } else { 0 };
        let hl = 20 + optlen;
        if 34 + hl + payload.len() > TX_LEN {
            return false;
        }
        {
            let t = &mut tx_mut()[34..];
            put16(&mut t[0..], c.sport);
            put16(&mut t[2..], c.dport);
            put32(&mut t[4..], c.snd_nxt);
            put32(&mut t[8..], if flags & ACK != 0 { c.rcv_nxt } else { 0 });
            t[12] = ((hl / 4) as u8) << 4;
            t[13] = flags;
            put16(&mut t[14..], TCP_WIN);
            put16(&mut t[16..], 0); // checksum slot
            put16(&mut t[18..], 0); // urgent
            if mss_opt {
                t[20..24].copy_from_slice(&[2, 4, 0x05, 0x78]); // MSS 1400
            }
            t[hl..hl + payload.len()].copy_from_slice(payload);
        }
        let l4len = hl + payload.len();
        // Pseudo-header folded into the seed.
        let mut seed = 0u32;
        seed += be16(&self.ip[0..]) as u32 + be16(&self.ip[2..]) as u32;
        seed += be16(&c.dst[0..]) as u32 + be16(&c.dst[2..]) as u32;
        seed += 6 + l4len as u32;
        let ck = checksum(&tx_mut()[34..34 + l4len], seed);
        put16(&mut tx_mut()[34 + 16..], ck);
        let total = self.fill_ip(c.dmac, c.dst, 6, l4len);
        self.send_frame(total)
    }

    /// Three-way handshake. `snd_nxt`/`rcv_nxt` are live afterwards.
    fn tcp_connect(&mut self, dst: Ip, dport: u16) -> Result<Tcp, &'static str> {
        let dmac = self.resolve_mac(dst).ok_or("ARP failed")?;
        let mut c = Tcp {
            dst,
            dmac,
            sport: ephemeral_port(),
            dport,
            snd_nxt: timer::ticks().wrapping_mul(2654435761),
            rcv_nxt: 0,
        };
        for _ in 0..3 {
            self.tcp_seg(&mut c, SYN, &[], true);
            let deadline = now_ms().wrapping_add(3000);
            while before(deadline) {
                let Some(p) = self.poll_one() else {
                    sched::sleep_ms(2);
                    continue;
                };
                if p.proto == 6 && p.src_ip == c.dst && p.dst_port == c.sport && p.src_port == c.dport {
                    if p.tcp_flags & RST != 0 {
                        return Err("connection refused (RST)");
                    }
                    if p.tcp_flags & (SYN | ACK) == SYN | ACK
                        && p.tcp_ack == c.snd_nxt.wrapping_add(1)
                    {
                        c.snd_nxt = c.snd_nxt.wrapping_add(1);
                        c.rcv_nxt = p.tcp_seq.wrapping_add(1);
                        self.tcp_seg(&mut c, ACK, &[], false);
                        return Ok(c);
                    }
                }
            }
        }
        Err("connect timeout")
    }

    /// Send until the peer's ACK covers it (or the tries burn out).
    fn tcp_send_all(&mut self, c: &mut Tcp, data: &[u8]) -> Result<(), &'static str> {
        let end = c.snd_nxt.wrapping_add(data.len() as u32);
        for _ in 0..4 {
            self.tcp_seg(c, PSH | ACK, data, false);
            let deadline = now_ms().wrapping_add(2000);
            while before(deadline) {
                let Some(p) = self.poll_one() else {
                    sched::sleep_ms(2);
                    continue;
                };
                if p.proto == 6 && p.src_ip == c.dst && p.dst_port == c.sport && p.src_port == c.dport {
                    if p.tcp_flags & RST != 0 {
                        return Err("RST while sending");
                    }
                    if p.tcp_flags & ACK != 0 && p.tcp_ack.wrapping_sub(end) as i32 >= 0 {
                        c.snd_nxt = end;
                        return Ok(());
                    }
                }
            }
        }
        Err("send not acked")
    }
}

// ---- shell commands ---------------------------------------------------------

thyra_kernel::command!("net", "net [sniff]: DHCP bring-up, status, frame sniffer", |args| {
    match args.trim() {
        "sniff" => {
            if let Err(e) = link_up() {
                return kprintln!("net: {e}");
            }
            let mut guard = NET.lock();
            let n = guard.as_mut().unwrap();
            n.eth.set_promiscuous(true);
            let (mut frames, mut shown) = (0u32, 0u32);
            let deadline = now_ms().wrapping_add(5000);
            while before(deadline) {
                match n.eth.recv(rx_mut()) {
                    None => sched::sleep_ms(2),
                    Some(len) => {
                        frames += 1;
                        if shown < 8 && len >= 14 {
                            shown += 1;
                            let rx = rx_ref();
                            kprintln!(
                                "  {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} -> {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} type {:04x} len {len}",
                                rx[6], rx[7], rx[8], rx[9], rx[10], rx[11],
                                rx[0], rx[1], rx[2], rx[3], rx[4], rx[5],
                                be16(&rx[12..]),
                            );
                        }
                    }
                }
            }
            n.eth.set_promiscuous(false);
            kprintln!("sniffed 5 s: {frames} frame(s): {}", if frames > 0 { "PASS" } else { "FAIL" });
        }
        "" => {
            if let Err(e) = link_up() {
                return kprintln!("net: {e}");
            }
            {
                let guard = NET.lock();
                let n = guard.as_ref().unwrap();
                kprintln!(
                    "mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, {} Mb/s {} duplex",
                    n.mac[0], n.mac[1], n.mac[2], n.mac[3], n.mac[4], n.mac[5],
                    if n.speed100 { 100 } else { 10 },
                    if n.full_duplex { "full" } else { "half" },
                );
            }
            let t0 = now_ms();
            match dhcp_up() {
                Err(e) => kprintln!("dhcp: {e}: FAIL"),
                Ok((ip, mask, gw, dns, lease)) => {
                    let ms = now_ms().wrapping_sub(t0);
                    kprintln!(
                        "ip {} mask {} gw {} dns {}",
                        fmt_ip(ip), fmt_ip(mask), fmt_ip(gw), fmt_ip(dns)
                    );
                    if lease > 0 {
                        kprintln!("lease {lease} s, acquired in {ms} ms: PASS");
                    } else {
                        kprintln!("lease already held: PASS");
                    }
                }
            }
        }
        _ => kprintln!("usage: net [sniff]"),
    }
});

thyra_kernel::command!("ntp", "ntp [server]: SNTP time, sets the RTC (UTC)", |args| {
    let host = if args.trim().is_empty() { "pool.ntp.org" } else { args.trim() };
    let up = NET.lock().as_ref().map(|n| n.ip != [0, 0, 0, 0]).unwrap_or(false);
    if !up {
        return kprintln!("ntp: run `net` first");
    }
    let ip = match resolve(host) {
        Err(e) => return kprintln!("ntp: resolve {host}: {e}"),
        Ok(ip) => ip,
    };
    kprintln!("{host} is {}", fmt_ip(ip));
    match sntp(ip) {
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
    let up = NET.lock().as_ref().map(|n| n.ip != [0, 0, 0, 0]).unwrap_or(false);
    if !up {
        return kprintln!("http: run `net` first");
    }
    let ip = match resolve(host) {
        Err(e) => return kprintln!("http: resolve {host}: {e}"),
        Ok(ip) => ip,
    };
    kprintln!("{host} is {}, connecting :80", fmt_ip(ip));

    let mut guard = NET.lock();
    let n = guard.as_mut().unwrap();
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
    while !fin && before(deadline) {
        let Some(p) = n.poll_one() else {
            sched::sleep_ms(2);
            continue;
        };
        if p.proto != 6 || p.src_ip != c.dst || p.dst_port != c.sport || p.src_port != c.dport {
            continue;
        }
        if p.tcp_flags & RST != 0 {
            kprintln!("http: RST from server");
            break;
        }
        if p.tcp_seq != c.rcv_nxt {
            n.tcp_seg(&mut c, ACK, &[], false); // dup/ooo: re-ACK
            continue;
        }
        let dlen = p.payload_len;
        if dlen > 0 {
            total += dlen;
            // The console drops bytes under sustained load: print in
            // paced chunks, cap the dump, keep counting.
            const CAP: usize = 4096;
            let show = dlen.min(CAP.saturating_sub(printed));
            let mut i = 0;
            while i < show {
                let end = (i + 256).min(show);
                let chunk = &rx_ref()[p.payload_off + i..p.payload_off + end];
                if let Ok(s) = core::str::from_utf8(chunk) {
                    thyra_kernel::kprint!("{s}");
                }
                sched::sleep_ms(20);
                i = end;
            }
            printed += show;
        }
        c.rcv_nxt = c.rcv_nxt.wrapping_add(dlen as u32);
        if p.tcp_flags & FIN != 0 {
            fin = true;
            c.rcv_nxt = c.rcv_nxt.wrapping_add(1);
        }
        n.tcp_seg(&mut c, ACK, &[], false);
    }
    if fin {
        // Our side closes too; one FIN, best-effort ACK wait.
        n.tcp_seg(&mut c, FIN | ACK, &[], false);
        let deadline = now_ms().wrapping_add(1000);
        while before(deadline) {
            let Some(p) = n.poll_one() else {
                sched::sleep_ms(2);
                continue;
            };
            if p.proto == 6 && p.dst_port == c.sport && p.tcp_flags & ACK != 0 {
                break;
            }
        }
    }
    kprintln!("");
    kprintln!(
        "http: {total} byte(s) received{}, {}",
        if printed < total { " (print capped at 4 KiB)" } else { "" },
        if fin { "closed cleanly: PASS" } else { "no FIN: FAIL" }
    );
});
