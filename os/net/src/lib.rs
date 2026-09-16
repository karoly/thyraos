//! A deliberately small IPv4 stack over any [`thyra_hal::EthDevice`]:
//! ARP, ICMP echo, UDP (DHCP client with lease renewal, DNS, SNTP)
//! and a single-connection TCP client. Everything is polled: whoever
//! holds the [`Netif`] pumps the wire, and while waiting for its own
//! packet the stack answers ARP requests and pings. A platform task
//! that calls [`Netif::poll`] + [`Netif::dhcp_maintain`] between
//! commands makes the board reachable at all times.
//!
//! No allocation, no interrupts, no threads of its own: time comes in
//! as two function pointers (`now_ms`, `sleep_ms`) the platform
//! supplies, frame scratch as two `'static` buffers the platform
//! places wherever its memory map wants them (on the H745 that is a
//! DMA-reachable AXI slice, because neither the shell stack nor DTCM
//! could hold them; both were tried and both fell over on silicon).

#![no_std]

#[cfg(test)]
extern crate std;

pub mod ble;

use thyra_hal::EthDevice;

pub type Ip = [u8; 4];

pub const RX_LEN: usize = 1600;
pub const TX_LEN: usize = 1600; // full frames: the speedtest floods 1400-byte payloads

const BCAST_MAC: [u8; 6] = [0xFF; 6];
pub const BCAST_IP: Ip = [255, 255, 255, 255];

const ET_IP: u16 = 0x0800;
const ET_ARP: u16 = 0x0806;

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

/// `192.168.1.106`-style display without allocating.
pub fn fmt_ip(ip: Ip) -> impl core::fmt::Display {
    struct D(Ip);
    impl core::fmt::Display for D {
        fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
            write!(f, "{}.{}.{}.{}", self.0[0], self.0[1], self.0[2], self.0[3])
        }
    }
    D(ip)
}

pub fn parse_ip(s: &str) -> Option<Ip> {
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

// ---- the interface ---------------------------------------------------------

/// What a received frame meant to the caller currently waiting; the
/// payload sits at `payload_off` inside the RX scratch, reachable via
/// [`Netif::payload`].
pub struct Pkt {
    pub proto: u8, // 17 udp, 6 tcp
    pub src_ip: Ip,
    pub src_port: u16,
    pub dst_port: u16,
    pub payload_off: usize,
    pub payload_len: usize,
    pub tcp_flags: u8,
    pub tcp_seq: u32,
    pub tcp_ack: u32,
}

/// Lease bookkeeping the DHCP client maintains.
#[derive(Clone, Copy)]
struct Lease {
    server: Ip,
    /// Seconds granted; 0 while unbound.
    secs: u32,
    /// `now_ms` at the moment of the ACK.
    t0_ms: u32,
    /// Backoff marker for failed renewals.
    last_try_ms: u32,
}

/// Something the background maintainer wants logged.
pub enum DhcpEvent {
    Renewed { lease_s: u32 },
    /// The lease ran out and the address was dropped.
    Lost,
}

pub struct Netif<D: EthDevice> {
    dev: D,
    mac: [u8; 6],
    ip: Ip,
    mask: Ip,
    gw: Ip,
    dns: Ip,
    ip_id: u16,
    arp: [([u8; 4], [u8; 6]); 4],
    arp_n: usize,
    lease: Lease,
    rx: &'static mut [u8; RX_LEN],
    tx: &'static mut [u8; TX_LEN],
    now_ms: fn() -> u32,
    sleep_ms: fn(u32),
    /// Seed for ephemeral ports / DNS ids / TCP ISNs.
    salt: u32,
}

impl<D: EthDevice> Netif<D> {
    pub fn new(
        dev: D,
        mac: [u8; 6],
        rx: &'static mut [u8; RX_LEN],
        tx: &'static mut [u8; TX_LEN],
        now_ms: fn() -> u32,
        sleep_ms: fn(u32),
    ) -> Netif<D> {
        let salt = now_ms().wrapping_mul(2654435761) ^ u32::from_le_bytes([mac[2], mac[3], mac[4], mac[5]]);
        Netif {
            dev,
            mac,
            ip: [0; 4],
            mask: [0; 4],
            gw: [0; 4],
            dns: [0; 4],
            ip_id: now_ms() as u16,
            arp: [([0; 4], [0; 6]); 4],
            arp_n: 0,
            lease: Lease { server: [0; 4], secs: 0, t0_ms: 0, last_try_ms: 0 },
            rx,
            tx,
            now_ms,
            sleep_ms,
            salt,
        }
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    pub fn ip(&self) -> Ip {
        self.ip
    }

    pub fn mask(&self) -> Ip {
        self.mask
    }

    pub fn gw(&self) -> Ip {
        self.gw
    }

    pub fn dns(&self) -> Ip {
        self.dns
    }

    pub fn bound(&self) -> bool {
        self.ip != [0, 0, 0, 0]
    }

    /// Seconds of lease left, when bound by DHCP.
    pub fn lease_left_s(&self) -> Option<u32> {
        if self.lease.secs == 0 {
            return None;
        }
        let used = self.now().wrapping_sub(self.lease.t0_ms) / 1000;
        Some(self.lease.secs.saturating_sub(used))
    }

    pub fn device(&mut self) -> &mut D {
        &mut self.dev
    }

    /// The payload bytes a [`Pkt`] points at.
    pub fn payload(&self, p: &Pkt) -> &[u8] {
        &self.rx[p.payload_off..p.payload_off + p.payload_len]
    }

    fn now(&self) -> u32 {
        (self.now_ms)()
    }

    fn nap(&self) {
        (self.sleep_ms)(2);
    }

    fn deadline(&self, ms: u32) -> u32 {
        self.now().wrapping_add(ms)
    }

    fn before(&self, deadline: u32) -> bool {
        (self.now().wrapping_sub(deadline) as i32) < 0
    }

    fn eport(&mut self) -> u16 {
        self.salt = self.salt.wrapping_mul(1664525).wrapping_add(1013904223);
        49152 | (self.salt as u16 & 0x3FFF)
    }

    // ---- one polled packet -------------------------------------------------

    /// Pull one frame into the RX scratch; ARP and ICMP echo are
    /// answered right here, UDP and TCP addressed to us come back for
    /// the caller. None means the ring was empty or the frame was
    /// noise. A packet nobody waits for is simply dropped by ignoring
    /// the return value: this stack has no queues.
    pub fn poll(&mut self) -> Option<Pkt> {
        let n = self.dev.recv(&mut self.rx[..])?;
        if n < 14 {
            return None;
        }
        match be16(&self.rx[12..]) {
            ET_ARP if n >= 42 => {
                let (op, sender_mac, sender_ip, target_ip) = {
                    let f = &self.rx;
                    (
                        be16(&f[20..]),
                        f[22..28].try_into().unwrap(),
                        f[28..32].try_into().unwrap(),
                        f[38..42].try_into().unwrap(),
                    )
                };
                let (sender_mac, sender_ip, target_ip): ([u8; 6], Ip, Ip) =
                    (sender_mac, sender_ip, target_ip);
                if sender_ip != [0, 0, 0, 0] {
                    self.arp_learn(sender_ip, sender_mac);
                }
                if op == 1 && target_ip == self.ip && self.bound() {
                    let reply = self.arp_frame(2, sender_mac, sender_ip);
                    self.dev.send(&reply);
                }
                None
            }
            ET_IP if n >= 34 => {
                let (ihl, proto, src_ip, dst_ip, src_mac) = {
                    let f = &self.rx;
                    if f[14] >> 4 != 4 {
                        return None;
                    }
                    (
                        ((f[14] & 0xF) as usize) * 4,
                        f[23],
                        f[26..30].try_into().unwrap(),
                        <Ip>::try_from(&f[30..34]).unwrap(),
                        <[u8; 6]>::try_from(&f[6..12]).unwrap(),
                    )
                };
                let (src_ip, dst_ip): (Ip, Ip) = (src_ip, dst_ip);
                if n < 14 + ihl + 6 {
                    return None;
                }
                // Ours, the limited broadcast, or our subnet's directed
                // broadcast (the form a host on another interface, or
                // behind a VPN default route, can actually send here).
                let directed = self.bound()
                    && (0..4).all(|i| dst_ip[i] == (self.ip[i] | !self.mask[i]));
                if dst_ip != self.ip && dst_ip != BCAST_IP && !directed {
                    return None;
                }
                // Glean the sender's MAC from the frame itself: a peer
                // that cached us silently (say, from our own broadcast
                // ARP request) sends unicast IP with no ARP exchange
                // for the cache to overhear, and the echo responder
                // needs a reply address. Found on silicon: the Mac's
                // pings died right here as long as only true ARP
                // frames fed the cache.
                if self.bound() && same_subnet(src_ip, self.ip, self.mask) {
                    self.arp_learn(src_ip, src_mac);
                }
                let f = &self.rx;
                let total = (be16(&f[16..]) as usize).min(n - 14);
                let l4 = 14 + ihl;
                let l4len = total.saturating_sub(ihl);
                match proto {
                    1 if l4len >= 8 && f[l4] == 8 => {
                        self.icmp_echo_reply(src_ip, l4, l4len);
                        None
                    }
                    17 if l4len >= 8 => {
                        let f = &self.rx;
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
                        let f = &self.rx;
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
            self.dev.send(&req);
            let deadline = self.deadline(500);
            while self.before(deadline) {
                self.poll();
                if let Some(e) = self.arp.iter().find(|e| e.0 == hop) {
                    return Some(e.1);
                }
                self.nap();
            }
        }
        None
    }

    /// Mirror an echo request sitting in the RX scratch back at its
    /// sender.
    fn icmp_echo_reply(&mut self, dst: Ip, l4: usize, l4len: usize) {
        let Some(dmac) = self.arp.iter().find(|e| e.0 == dst).map(|e| e.1) else {
            return; // they just talked to us; nearly always cached
        };
        let len = l4len.min(TX_LEN - 34);
        {
            let Netif { rx, tx, .. } = self;
            tx[34..34 + len].copy_from_slice(&rx[l4..l4 + len]);
            tx[34] = 0; // echo reply
            put16(&mut tx[36..], 0);
            let ck = checksum(&tx[34..34 + len], 0);
            put16(&mut tx[36..], ck);
        }
        let total = self.fill_ip(dmac, dst, 1, len);
        self.dev.send(&self.tx[..total]);
    }

    /// Ethernet + IPv4 headers around an L4 payload already placed in
    /// the TX scratch at offset 34. Returns the frame length.
    fn fill_ip(&mut self, dmac: [u8; 6], dst: Ip, proto: u8, l4len: usize) -> usize {
        self.ip_id = self.ip_id.wrapping_add(1);
        let ip_id = self.ip_id;
        let (our_ip, our_mac) = (self.ip, self.mac);
        let f = &mut self.tx;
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
    pub fn send_udp(&mut self, dst: Ip, dst_port: u16, src_port: u16, payload: &[u8]) -> bool {
        if payload.len() > TX_LEN - 42 {
            return false;
        }
        let Some(dmac) = self.resolve_mac(dst) else {
            return false;
        };
        {
            let tx = &mut self.tx;
            put16(&mut tx[34..], src_port);
            put16(&mut tx[36..], dst_port);
            put16(&mut tx[38..], 8 + payload.len() as u16);
            put16(&mut tx[40..], 0);
            tx[42..42 + payload.len()].copy_from_slice(payload);
        }
        let total = self.fill_ip(dmac, dst, 17, 8 + payload.len());
        self.dev.send(&self.tx[..total])
    }

    // ---- DHCP --------------------------------------------------------------

    /// One DHCP request/reply exchange. `unicast_ciaddr` selects the
    /// renewal shape: ciaddr filled, straight to the server, no
    /// requested-ip/server-id options (RFC 2131's RENEWING state).
    /// Returns (yiaddr, server, mask, gw, dns, lease_s).
    #[allow(clippy::too_many_arguments)]
    fn dhcp_leg(
        &mut self,
        xid: u32,
        msg_type: u8,
        req_ip: Ip,
        server: Ip,
        unicast_ciaddr: bool,
        want_types: &[u8],
        wait_ms: u32,
        tries: u32,
    ) -> Option<(Ip, Ip, Ip, Ip, Ip, u32)> {
        let mut p = [0u8; 300];
        p[0] = 1; // BOOTREQUEST
        p[1] = 1; // ethernet
        p[2] = 6;
        put32(&mut p[4..], xid);
        if !unicast_ciaddr {
            put16(&mut p[10..], 0x8000); // please broadcast the reply
        } else {
            p[12..16].copy_from_slice(&self.ip); // ciaddr
        }
        p[28..34].copy_from_slice(&self.mac);
        put32(&mut p[236..], 0x63825363); // magic cookie
        let mut o = 240;
        p[o] = 53;
        p[o + 1] = 1;
        p[o + 2] = msg_type;
        o += 3;
        if !unicast_ciaddr {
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
        }
        p[o..o + 6].copy_from_slice(&[55, 4, 1, 3, 6, 51]);
        o += 6;
        p[o] = 255;
        o += 1;

        let dst = if unicast_ciaddr { server } else { BCAST_IP };
        for _ in 0..tries {
            if !self.send_udp(dst, 67, 68, &p[..o]) {
                return None;
            }
            let deadline = self.deadline(wait_ms);
            while self.before(deadline) {
                let Some(pkt) = self.poll() else {
                    self.nap();
                    continue;
                };
                if pkt.proto != 17 || pkt.dst_port != 68 {
                    continue;
                }
                let d = self.payload(&pkt);
                if d.len() < 244 || d[0] != 2 || be32(&d[4..]) != xid || be32(&d[236..]) != 0x63825363
                {
                    continue;
                }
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
                if want_types.contains(&mtype) {
                    return Some((yiaddr, sid, mask, gw, dns, lease));
                }
            }
        }
        None
    }

    /// Discover/offer/request/ack from scratch. Returns the lease
    /// seconds granted.
    pub fn dhcp_acquire(&mut self) -> Result<u32, &'static str> {
        let xid = 0x7A00_0000 | (self.now() & 0xFF_FFFF);
        let (offer_ip, sid, ..) = self
            .dhcp_leg(xid, 1, [0; 4], [0; 4], false, &[2], 3000, 3)
            .ok_or("no DHCP offer")?;
        let (ip, _, mask, gw, dns, lease) = self
            .dhcp_leg(xid, 3, offer_ip, sid, false, &[5], 3000, 3)
            .ok_or("no DHCP ack")?;
        self.ip = ip;
        self.mask = mask;
        self.gw = gw;
        self.dns = dns;
        self.lease = Lease { server: sid, secs: lease, t0_ms: self.now(), last_try_ms: 0 };
        Ok(lease)
    }

    /// Renew the current lease right now (RENEWING-state REQUEST to
    /// the server). Returns the fresh lease seconds.
    pub fn dhcp_renew(&mut self) -> Result<u32, &'static str> {
        if !self.bound() || self.lease.secs == 0 {
            return Err("no DHCP lease to renew");
        }
        let xid = 0x7A50_0000 | (self.now() & 0xF_FFFF);
        let server = self.lease.server;
        let (_, _, _, _, _, lease) = self
            .dhcp_leg(xid, 3, [0; 4], server, true, &[5], 2000, 2)
            .ok_or("no ACK from the DHCP server")?;
        self.lease.secs = if lease > 0 { lease } else { self.lease.secs };
        self.lease.t0_ms = self.now();
        self.lease.last_try_ms = 0;
        Ok(self.lease.secs)
    }

    /// Call periodically (a background task, between commands): renews
    /// at half-life with a 60 s retry backoff, drops the address when
    /// the lease truly expires.
    pub fn dhcp_maintain(&mut self) -> Option<DhcpEvent> {
        if !self.bound() || self.lease.secs == 0 {
            return None;
        }
        let now = self.now();
        let elapsed_s = now.wrapping_sub(self.lease.t0_ms) / 1000;
        if elapsed_s >= self.lease.secs {
            self.ip = [0; 4];
            self.lease.secs = 0;
            return Some(DhcpEvent::Lost);
        }
        if elapsed_s < self.lease.secs / 2 {
            return None;
        }
        if self.lease.last_try_ms != 0 && now.wrapping_sub(self.lease.last_try_ms) < 60_000 {
            return None;
        }
        self.lease.last_try_ms = now;
        match self.dhcp_renew() {
            Ok(lease_s) => Some(DhcpEvent::Renewed { lease_s }),
            Err(_) => None, // backoff timer armed; expiry is the backstop
        }
    }

    // ---- DNS + SNTP --------------------------------------------------------

    /// A-record lookup via the DHCP-supplied resolver. Dotted quads
    /// skip the network entirely.
    pub fn resolve(&mut self, name: &str) -> Result<Ip, &'static str> {
        if let Some(ip) = parse_ip(name) {
            return Ok(ip);
        }
        if self.dns == [0, 0, 0, 0] {
            return Err("no DNS server");
        }
        let mut q = [0u8; 300];
        let id = self.now() as u16;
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

        let sport = self.eport();
        let dns_ip = self.dns;
        for _ in 0..3 {
            if !self.send_udp(dns_ip, 53, sport, &q[..o]) {
                return Err("DNS send failed (ARP?)");
            }
            let deadline = self.deadline(3000);
            while self.before(deadline) {
                let Some(pkt) = self.poll() else {
                    self.nap();
                    continue;
                };
                if pkt.proto != 17 || pkt.src_ip != dns_ip || pkt.dst_port != sport {
                    continue;
                }
                let d = self.payload(&pkt);
                if d.len() <= 12 || be16(d) != id {
                    continue;
                }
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
        Err("DNS timeout")
    }

    /// SNTP: one request, the server's transmit timestamp, as unix
    /// seconds.
    pub fn sntp(&mut self, server: Ip) -> Result<u32, &'static str> {
        let mut p = [0u8; 48];
        p[0] = 0x23; // LI 0, version 4, client
        let sport = self.eport();
        for _ in 0..3 {
            if !self.send_udp(server, 123, sport, &p) {
                return Err("NTP send failed (ARP?)");
            }
            let deadline = self.deadline(3000);
            while self.before(deadline) {
                let Some(pkt) = self.poll() else {
                    self.nap();
                    continue;
                };
                if pkt.proto != 17 || pkt.src_ip != server || pkt.dst_port != sport {
                    continue;
                }
                let d = self.payload(&pkt);
                if d.len() >= 48 {
                    // 1900 -> 1970 epoch shift.
                    return Ok(be32(&d[40..]).wrapping_sub(2_208_988_800));
                }
            }
        }
        Err("NTP timeout")
    }

    // ---- TCP client --------------------------------------------------------

    // The stream side of the stack. Every wait for "the peer's next
    // segment for this connection" goes through `await_matching`;
    // callers never see a segment they did not ask for, and the
    // receive path (`tcp_recv`) hands back only in-order data it has
    // already acknowledged, or the reason there is no more.

    fn tcp_seg(&mut self, c: &mut TcpConn, flags: u8, payload: &[u8], mss_opt: bool) -> bool {
        let optlen = if mss_opt { 4 } else { 0 };
        let hl = 20 + optlen;
        if 34 + hl + payload.len() > TX_LEN {
            return false;
        }
        {
            let t = &mut self.tx[34..];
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
        let ck = checksum(&self.tx[34..34 + l4len], seed);
        put16(&mut self.tx[34 + 16..], ck);
        let total = self.fill_ip(c.dmac, c.dst, 6, l4len);
        self.dev.send(&self.tx[..total])
    }

    /// Poll until a packet satisfies `want`, or `deadline` passes. With
    /// an empty ring the handshake-shaped waits nap; a stream being
    /// received spins instead, because a 2 ms nap at line rate overruns
    /// an 8-deep RX ring and every drop costs a retransmit.
    fn await_matching(&mut self, deadline: u32, spin: bool, want: impl Fn(&Pkt) -> bool) -> Option<Pkt> {
        while self.before(deadline) {
            match self.poll() {
                Some(p) if want(&p) => return Some(p),
                Some(_) => {}
                None if spin => core::hint::spin_loop(),
                None => self.nap(),
            }
        }
        None
    }

    /// Passive open: wait for a SYN to `port`, answer it, return the
    /// connection once the peer's ACK lands. If that ACK carried data
    /// it is dropped here; TCP's retransmit covers it.
    pub fn tcp_accept(&mut self, port: u16, timeout_ms: u32) -> Result<TcpConn, &'static str> {
        let deadline = self.deadline(timeout_ms);
        let p = self
            .await_matching(deadline, false, |p| {
                p.proto == 6 && p.dst_port == port && p.tcp_flags & (SYN | ACK) == SYN
            })
            .ok_or("no connection")?;
        let dmac = self.resolve_mac(p.src_ip).ok_or("ARP failed")?;
        self.salt = self.salt.wrapping_mul(1664525).wrapping_add(1013904223);
        let mut c = TcpConn {
            dst: p.src_ip,
            dmac,
            sport: port,
            dport: p.src_port,
            snd_nxt: self.salt,
            rcv_nxt: p.tcp_seq.wrapping_add(1),
            fin_seen: false,
        };
        self.tcp_seg(&mut c, SYN | ACK, &[], true);
        let hs = self.deadline(3000);
        while let Some(q) = self.await_matching(hs, false, |q| tcp_matches(&c, q)) {
            if q.tcp_flags & RST != 0 {
                return Err("RST in handshake");
            }
            if q.tcp_flags & ACK != 0 && q.tcp_ack == c.snd_nxt.wrapping_add(1) {
                c.snd_nxt = c.snd_nxt.wrapping_add(1);
                return Ok(c);
            }
        }
        Err("handshake ACK lost")
    }

    /// Three-way handshake; `snd_nxt`/`rcv_nxt` are live afterwards.
    pub fn tcp_connect(&mut self, dst: Ip, dport: u16) -> Result<TcpConn, &'static str> {
        let dmac = self.resolve_mac(dst).ok_or("ARP failed")?;
        self.salt = self.salt.wrapping_mul(1664525).wrapping_add(1013904223);
        let mut c = TcpConn {
            dst,
            dmac,
            sport: self.eport(),
            dport,
            snd_nxt: self.salt,
            rcv_nxt: 0,
            fin_seen: false,
        };
        for _ in 0..3 {
            self.tcp_seg(&mut c, SYN, &[], true);
            let deadline = self.deadline(3000);
            while let Some(p) = self.await_matching(deadline, false, |p| tcp_matches(&c, p)) {
                if p.tcp_flags & RST != 0 {
                    return Err("connection refused (RST)");
                }
                if p.tcp_flags & (SYN | ACK) == SYN | ACK && p.tcp_ack == c.snd_nxt.wrapping_add(1) {
                    c.snd_nxt = c.snd_nxt.wrapping_add(1);
                    c.rcv_nxt = p.tcp_seq.wrapping_add(1);
                    self.tcp_seg(&mut c, ACK, &[], false);
                    return Ok(c);
                }
            }
        }
        Err("connect timeout")
    }

    /// Send until the peer's ACK covers it (or the tries burn out).
    pub fn tcp_send_all(&mut self, c: &mut TcpConn, data: &[u8]) -> Result<(), &'static str> {
        let end = c.snd_nxt.wrapping_add(data.len() as u32);
        for _ in 0..4 {
            self.tcp_seg(c, PSH | ACK, data, false);
            let deadline = self.deadline(2000);
            while let Some(p) = self.await_matching(deadline, false, |p| tcp_matches(c, p)) {
                if p.tcp_flags & RST != 0 {
                    return Err("RST while sending");
                }
                if p.tcp_flags & ACK != 0 && p.tcp_ack.wrapping_sub(end) as i32 >= 0 {
                    c.snd_nxt = end;
                    return Ok(());
                }
            }
        }
        Err("send not acked")
    }

    /// The next in-order segment of `c` that carries data, already
    /// acknowledged; or why there will be no more: the peer's FIN
    /// (acknowledged as well), a reset, or `timeout_ms` passing with
    /// nothing in order. Duplicate and out-of-order segments are
    /// re-acknowledged and skipped, bare ACKs are skipped, and a FIN
    /// riding on data is reported by the call after that data. The
    /// payload is read with [`Netif::payload`] before the next call.
    pub fn tcp_recv(&mut self, c: &mut TcpConn, timeout_ms: u32) -> Result<Pkt, TcpEnd> {
        if c.fin_seen {
            return Err(TcpEnd::Fin);
        }
        let deadline = self.deadline(timeout_ms);
        loop {
            let Some(p) = self.await_matching(deadline, true, |p| tcp_matches(c, p)) else {
                return Err(TcpEnd::Timeout);
            };
            if p.tcp_flags & RST != 0 {
                return Err(TcpEnd::Reset);
            }
            if p.tcp_seq != c.rcv_nxt {
                self.tcp_seg(c, ACK, &[], false); // tell the peer where we are
                continue;
            }
            let fin = p.tcp_flags & FIN != 0;
            if p.payload_len == 0 && !fin {
                continue; // a bare ACK for something we sent
            }
            c.rcv_nxt = c.rcv_nxt.wrapping_add(p.payload_len as u32);
            if fin {
                c.rcv_nxt = c.rcv_nxt.wrapping_add(1);
                c.fin_seen = true;
            }
            self.tcp_seg(c, ACK, &[], false);
            if p.payload_len > 0 {
                return Ok(p);
            }
            return Err(TcpEnd::Fin);
        }
    }

    /// Our side of the close: FIN, then a best-effort wait for its ACK.
    pub fn tcp_close(&mut self, c: &mut TcpConn) {
        self.tcp_seg(c, FIN | ACK, &[], false);
        let deadline = self.deadline(1000);
        self.await_matching(deadline, false, |p| {
            p.proto == 6 && p.dst_port == c.sport && p.tcp_flags & ACK != 0
        });
    }

    /// Fix the interface address without DHCP (host tests).
    #[cfg(test)]
    pub(crate) fn set_addr_for_test(&mut self, ip: Ip, mask: Ip) {
        self.ip = ip;
        self.mask = mask;
    }
}

/// Does this packet belong to this connection?
fn tcp_matches(c: &TcpConn, p: &Pkt) -> bool {
    p.proto == 6 && p.src_ip == c.dst && p.dst_port == c.sport && p.src_port == c.dport
}

const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const PSH: u8 = 0x08;
const ACK: u8 = 0x10;

const TCP_WIN: u16 = 8760; // six MSS: deep enough to stream, shallow enough for the 8-deep RX ring

pub struct TcpConn {
    dst: Ip,
    dmac: [u8; 6],
    sport: u16,
    dport: u16,
    snd_nxt: u32,
    rcv_nxt: u32,
    /// The peer's FIN has been acknowledged; the stream has no more data.
    fin_seen: bool,
}

/// Why [`Netif::tcp_recv`] has no more data.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TcpEnd {
    /// The peer closed; its FIN has been acknowledged.
    Fin,
    /// The peer reset the connection.
    Reset,
    /// Nothing in order arrived within the caller's timeout.
    Timeout,
}

#[cfg(test)]
mod tests;
