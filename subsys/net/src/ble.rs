//! Bluetooth LE peripheral, the protocol half: PDU building and
//! parsing, the data-channel selection algorithm, link-control
//! responses, and an ATT/GATT server holding the GAP, GATT and
//! Battery services. No hardware here and no timing: the radio
//! driver owns the air interface and calls in with received bytes;
//! everything to transmit goes out through a small fixed queue the
//! driver drains at its own pace. That split keeps the 150 us
//! turnaround decisions in the driver hot path and the protocol
//! work (which may take as long as it likes between connection
//! events) in plain testable code.
//!
//! Scope: one connection, no encryption, no data-length or PHY
//! updates (both are declined, which pins the link to 27-byte
//! packets on 1 Mbit), ATT_MTU 23 so every ATT exchange fits one
//! link-layer packet.

// ---- constants fixed by the specification ---------------------------------

/// Advertising access address and CRC init, shared by every device.
pub const ADV_AA: u32 = 0x8E89_BED6;
pub const ADV_CRC_INIT: u32 = 0x0055_5555;

/// Largest link-layer data payload without length extension.
pub const LL_PAYLOAD_MAX: usize = 27;

/// ATT_MTU we operate at (the default; requests to raise it are
/// answered with this same value).
pub const ATT_MTU: usize = 23;

/// Frequency offset above 2400 MHz for a channel index. Data
/// channels 0..36 interleave around the three advertising channels
/// 37/38/39, which sit at 2402/2426/2480.
pub fn ch_freq(ch: u8) -> u8 {
    match ch {
        37 => 2,
        38 => 26,
        39 => 80,
        0..=10 => 4 + 2 * ch,
        _ => 6 + 2 * ch,
    }
}

// ---- advertising PDUs ------------------------------------------------------

fn put_ad(buf: &mut [u8], n: &mut usize, ty: u8, body: &[u8]) {
    buf[*n] = 1 + body.len() as u8;
    buf[*n + 1] = ty;
    buf[*n + 2..*n + 2 + body.len()].copy_from_slice(body);
    *n += 2 + body.len();
}

const BATTERY_SERVICE: [u8; 2] = [0x0F, 0x18]; // 0x180F little-endian

/// Connectable undirected advertisement: Flags, the Battery Service
/// UUID, battery level as service data, and the device name. Header
/// type 0 with TxAdd=1 (random static address); the channel-selection
/// bit stays clear, so an initiator must use selection algorithm #1,
/// the one we implement.
pub fn build_adv_ind(buf: &mut [u8], addr: &[u8; 6], name: &[u8], battery_pct: u8) -> usize {
    buf[0] = 0x40;
    buf[2..8].copy_from_slice(addr);
    let mut n = 8;
    put_ad(buf, &mut n, 0x01, &[0x06]); // LE General Discoverable, no BR/EDR
    put_ad(buf, &mut n, 0x03, &BATTERY_SERVICE);
    put_ad(buf, &mut n, 0x16, &[BATTERY_SERVICE[0], BATTERY_SERVICE[1], battery_pct]);
    put_ad(buf, &mut n, 0x09, name);
    buf[1] = (n - 2) as u8;
    n
}

/// SCAN_RSP for active scanners: just the name again. Type 4, TxAdd=1.
pub fn build_scan_rsp(buf: &mut [u8], addr: &[u8; 6], name: &[u8]) -> usize {
    buf[0] = 0x44;
    buf[2..8].copy_from_slice(addr);
    let mut n = 8;
    put_ad(buf, &mut n, 0x09, name);
    buf[1] = (n - 2) as u8;
    n
}

// ---- CONNECT_IND -----------------------------------------------------------

/// Everything the initiator dictates in CONNECT_IND's LLData.
/// Times keep their on-air units: winsize/winoffset/interval in
/// 1.25 ms, timeout in 10 ms.
#[derive(Clone, Copy)]
pub struct ConnParams {
    pub aa: u32,
    pub crc_init: u32,
    pub win_size: u8,
    pub win_offset: u16,
    pub interval: u16,
    pub latency: u16,
    pub timeout: u16,
    pub ch_map: [u8; 5],
    pub hop: u8,
    pub sca: u8,
}

fn le16(b: &[u8]) -> u16 {
    b[0] as u16 | (b[1] as u16) << 8
}

/// Parse a received CONNECT_IND aimed at `our` address. Returns None
/// for other PDU types, other targets, or out-of-spec field values
/// (a malformed connection request is better refused than half
/// followed).
pub fn parse_connect_ind(pdu: &[u8], our: &[u8; 6]) -> Option<ConnParams> {
    if pdu.len() < 36 || pdu[0] & 0x0F != 0x05 || pdu[1] != 34 {
        return None;
    }
    if pdu[8..14] != our[..] {
        return None; // AdvA: someone else's advertiser
    }
    let d = &pdu[14..36]; // LLData
    let p = ConnParams {
        aa: u32::from_le_bytes([d[0], d[1], d[2], d[3]]),
        crc_init: d[4] as u32 | (d[5] as u32) << 8 | (d[6] as u32) << 16,
        win_size: d[7],
        win_offset: le16(&d[8..]),
        interval: le16(&d[10..]),
        latency: le16(&d[12..]),
        timeout: le16(&d[14..]),
        ch_map: [d[16], d[17], d[18], d[19], d[20]],
        hop: d[21] & 0x1F,
        sca: d[21] >> 5,
    };
    let used = ChannelSel::count_used(&p.ch_map);
    if !(6..=3200).contains(&p.interval)
        || !(5..=16).contains(&p.hop)
        || p.win_size == 0
        || p.timeout < 10
        || used < 2
    {
        return None;
    }
    Some(p)
}

// ---- data-channel selection, algorithm #1 ---------------------------------

/// The hop sequence: unmapped = (last + hop) mod 37 each event; a
/// channel the map disables is remapped to used[unmapped mod n_used].
/// A map update (LL_CHANNEL_MAP_IND) replaces the table but never
/// touches the unmapped counter, which is what keeps both sides in
/// step across the instant.
pub struct ChannelSel {
    used: [u8; 37],
    n_used: u8,
    map: [u8; 5],
    last_unmapped: u8,
    hop: u8,
}

impl ChannelSel {
    pub fn count_used(map: &[u8; 5]) -> u8 {
        let mut n = 0;
        for ch in 0..37 {
            if map[ch / 8] >> (ch % 8) & 1 == 1 {
                n += 1;
            }
        }
        n
    }

    pub fn new(map: [u8; 5], hop: u8) -> ChannelSel {
        let mut s = ChannelSel { used: [0; 37], n_used: 0, map: [0; 5], last_unmapped: 0, hop };
        s.set_map(map);
        s
    }

    pub fn set_map(&mut self, map: [u8; 5]) {
        self.map = map;
        self.n_used = 0;
        for ch in 0..37u8 {
            if map[ch as usize / 8] >> (ch % 8) & 1 == 1 {
                self.used[self.n_used as usize] = ch;
                self.n_used += 1;
            }
        }
    }

    /// Channel index for the next connection event.
    pub fn next(&mut self) -> u8 {
        self.last_unmapped = (self.last_unmapped + self.hop) % 37;
        let ch = self.last_unmapped;
        if self.map[ch as usize / 8] >> (ch % 8) & 1 == 1 {
            ch
        } else {
            self.used[(ch % self.n_used) as usize]
        }
    }
}

// ---- transmit queue --------------------------------------------------------

/// One outbound link-layer payload. `llid` is 1 (empty/continuation),
/// 2 (L2CAP start) or 3 (link control).
#[derive(Clone, Copy)]
pub struct Pdu {
    pub llid: u8,
    pub len: u8,
    pub data: [u8; LL_PAYLOAD_MAX],
}

impl Pdu {
    fn new(llid: u8, body: &[u8]) -> Pdu {
        let mut p = Pdu { llid, len: body.len() as u8, data: [0; LL_PAYLOAD_MAX] };
        p.data[..body.len()].copy_from_slice(body);
        p
    }
}

/// Fixed ring of PDUs waiting for air time. The driver pops one per
/// exchange; the host pushes responses between connection events.
/// Deep enough for a discovery burst; overflow drops and counts,
/// and ATT's request/response lockstep makes drops harmless in
/// practice (the peer retries).
pub struct TxQueue {
    q: [Pdu; 8],
    head: usize,
    tail: usize,
    pub dropped: u32,
}

impl TxQueue {
    pub const fn new() -> TxQueue {
        const EMPTY: Pdu = Pdu { llid: 0, len: 0, data: [0; LL_PAYLOAD_MAX] };
        TxQueue { q: [EMPTY; 8], head: 0, tail: 0, dropped: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    pub fn push(&mut self, p: Pdu) {
        if self.head.wrapping_sub(self.tail) >= self.q.len() {
            self.dropped += 1;
            return;
        }
        self.q[self.head % self.q.len()] = p;
        self.head = self.head.wrapping_add(1);
    }

    pub fn pop(&mut self) -> Option<Pdu> {
        if self.is_empty() {
            return None;
        }
        let p = self.q[self.tail % self.q.len()];
        self.tail = self.tail.wrapping_add(1);
        Some(p)
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.tail = 0;
    }
}

// ---- link-control procedures the driver must act on -----------------------

/// LL_CONNECTION_UPDATE_IND, to be applied when the event counter
/// reaches `instant`.
#[derive(Clone, Copy)]
pub struct ConnUpdate {
    pub win_size: u8,
    pub win_offset: u16,
    pub interval: u16,
    pub latency: u16,
    pub timeout: u16,
    pub instant: u16,
}

/// LL_CHANNEL_MAP_IND, ditto.
#[derive(Clone, Copy)]
pub struct MapUpdate {
    pub map: [u8; 5],
    pub instant: u16,
}

// ---- the GATT database -----------------------------------------------------

// Handle layout, fixed at build time:
//   1  primary service  GAP (0x1800)
//   2   characteristic  Device Name (0x2A00, read)
//   3    value
//   4   characteristic  Appearance (0x2A01, read)
//   5    value
//   6  primary service  GATT (0x1801), empty
//   7  primary service  Battery (0x180F)
//   8   characteristic  Battery Level (0x2A19, read|notify)
//   9    value
//  10    CCCD (0x2902, read/write)
const H_BATT_VALUE: u16 = 9;
const H_BATT_CCCD: u16 = 10;
const H_LAST: u16 = 10;

/// (handle, attribute type). Values come from `attr_value`.
const ATTRS: [(u16, u16); 10] = [
    (1, 0x2800),
    (2, 0x2803),
    (3, 0x2A00),
    (4, 0x2803),
    (5, 0x2A01),
    (6, 0x2800),
    (7, 0x2800),
    (8, 0x2803),
    (9, 0x2A19),
    (10, 0x2902),
];

/// End-of-group handle for each primary service declaration.
fn group_end(handle: u16) -> u16 {
    match handle {
        1 => 5,
        6 => 6,
        7 => H_LAST,
        _ => handle,
    }
}

// ---- ATT error codes -------------------------------------------------------

const E_INVALID_HANDLE: u8 = 0x01;
const E_WRITE_NOT_PERMITTED: u8 = 0x03;
const E_REQUEST_NOT_SUPPORTED: u8 = 0x06;
const E_INVALID_OFFSET: u8 = 0x07;
const E_ATTR_NOT_FOUND: u8 = 0x0A;
const E_UNSUPPORTED_GROUP_TYPE: u8 = 0x10;

// ---- the host --------------------------------------------------------------

/// Per-connection protocol state: link-control bookkeeping plus the
/// ATT server. The driver feeds every received data-channel payload
/// to [`Host::on_pdu`] and afterwards collects `conn_update` /
/// `map_update` / `disconnect` (they are decisions only the timing
/// engine can act on).
pub struct Host {
    name: &'static [u8],
    battery: u8,
    cccd: u16,
    version_answered: bool,
    pub disconnect: bool,
    pub conn_update: Option<ConnUpdate>,
    pub map_update: Option<MapUpdate>,
}

impl Host {
    pub const fn new(name: &'static [u8]) -> Host {
        Host {
            name,
            battery: 100,
            cccd: 0,
            version_answered: false,
            disconnect: false,
            conn_update: None,
            map_update: None,
        }
    }

    /// Fresh connection: subscriptions and one-shot procedure state
    /// do not survive a disconnect.
    pub fn reset(&mut self) {
        self.cccd = 0;
        self.version_answered = false;
        self.disconnect = false;
        self.conn_update = None;
        self.map_update = None;
    }

    /// New battery reading; notifies the peer if it subscribed.
    pub fn set_battery(&mut self, pct: u8, out: &mut TxQueue) {
        let changed = pct != self.battery;
        self.battery = pct;
        if changed && self.cccd & 1 != 0 {
            let mut b = [0u8; 8];
            b[4] = 0x1B; // ATT Handle Value Notification
            b[5..7].copy_from_slice(&H_BATT_VALUE.to_le_bytes());
            b[7] = pct;
            let n = self.l2cap_wrap(&mut b, 4);
            out.push(Pdu::new(2, &b[..n]));
        }
    }

    pub fn battery(&self) -> u8 {
        self.battery
    }

    /// One received data-channel payload (already de-duplicated by
    /// the driver's sequence-number handling).
    pub fn on_pdu(&mut self, llid: u8, payload: &[u8], out: &mut TxQueue) {
        match llid {
            3 => self.on_control(payload, out),
            2 => self.on_l2cap(payload, out),
            _ => {} // empty or stray continuation: nothing to do
        }
    }

    // ---- LLCP ----

    fn on_control(&mut self, p: &[u8], out: &mut TxQueue) {
        if p.is_empty() {
            return;
        }
        match p[0] {
            // LL_CONNECTION_UPDATE_IND
            0x00 if p.len() >= 12 => {
                self.conn_update = Some(ConnUpdate {
                    win_size: p[1],
                    win_offset: le16(&p[2..]),
                    interval: le16(&p[4..]),
                    latency: le16(&p[6..]),
                    timeout: le16(&p[8..]),
                    instant: le16(&p[10..]),
                });
            }
            // LL_CHANNEL_MAP_IND
            0x01 if p.len() >= 8 => {
                self.map_update = Some(MapUpdate {
                    map: [p[1], p[2], p[3], p[4], p[5]],
                    instant: le16(&p[6..]),
                });
            }
            // LL_TERMINATE_IND: the ack rides the event's own
            // sequence numbering; we just tear down.
            0x02 => self.disconnect = true,
            // LL_FEATURE_REQ: we implement no optional feature.
            0x08 => {
                let mut rsp = [0u8; 9];
                rsp[0] = 0x09; // LL_FEATURE_RSP
                out.push(Pdu::new(3, &rsp));
            }
            // LL_VERSION_IND: answer exactly once (two VERSION_INDs
            // on a link is a protocol violation).
            0x0C => {
                if !self.version_answered {
                    self.version_answered = true;
                    // 5.0 core, company id unassigned.
                    out.push(Pdu::new(3, &[0x0C, 0x09, 0xFF, 0xFF, 0x00, 0x00]));
                }
            }
            // Everything else (encryption, length update, PHY update,
            // ping, ...): declared unknown, which legally declines
            // the procedure and keeps the link at its defaults.
            op => out.push(Pdu::new(3, &[0x07, op])), // LL_UNKNOWN_RSP
        }
    }

    // ---- L2CAP ----

    /// Prefix `att_len` bytes of ATT payload (already placed at
    /// buf[4..]) with the L2CAP header for the ATT channel (4).
    /// Returns the full frame length.
    fn l2cap_wrap(&self, buf: &mut [u8], att_len: usize) -> usize {
        buf[0..2].copy_from_slice(&(att_len as u16).to_le_bytes());
        buf[2..4].copy_from_slice(&4u16.to_le_bytes());
        att_len + 4
    }

    fn on_l2cap(&mut self, p: &[u8], out: &mut TxQueue) {
        if p.len() < 4 {
            return;
        }
        let len = le16(&p[0..]) as usize;
        let cid = le16(&p[2..]);
        // ATT_MTU 23 keeps every conformant frame inside one packet;
        // a fragment (len beyond this PDU) would need reassembly we
        // deliberately do not carry.
        if cid != 4 || p.len() < 4 + len {
            return;
        }
        let mut rsp = [0u8; 4 + ATT_MTU];
        let n = self.att_request(&p[4..4 + len], &mut rsp[4..]);
        if n > 0 {
            let total = self.l2cap_wrap(&mut rsp, n);
            out.push(Pdu::new(2, &rsp[..total]));
        }
    }

    // ---- ATT server ----

    /// Copy attribute `handle`'s value into `buf`, returning its
    /// length. The table is static except the battery level and the
    /// CCCD.
    fn attr_value(&self, handle: u16, buf: &mut [u8]) -> usize {
        let v: &[u8] = match handle {
            1 => &[0x00, 0x18],
            2 => &[0x02, 3, 0, 0x00, 0x2A],
            3 => {
                buf[..self.name.len()].copy_from_slice(self.name);
                return self.name.len();
            }
            4 => &[0x02, 5, 0, 0x01, 0x2A],
            5 => &[0x00, 0x00], // appearance: unknown
            6 => &[0x01, 0x18],
            7 => &[0x0F, 0x18],
            8 => &[0x12, 9, 0, 0x19, 0x2A], // read|notify -> handle 9
            9 => &[self.battery],
            10 => {
                buf[..2].copy_from_slice(&self.cccd.to_le_bytes());
                return 2;
            }
            _ => return 0,
        };
        buf[..v.len()].copy_from_slice(v);
        v.len()
    }

    fn att_error(rsp: &mut [u8], req_op: u8, handle: u16, code: u8) -> usize {
        rsp[0] = 0x01;
        rsp[1] = req_op;
        rsp[2..4].copy_from_slice(&handle.to_le_bytes());
        rsp[4] = code;
        5
    }

    /// Handle one ATT request, writing the response PDU into `rsp`
    /// (which holds ATT_MTU bytes). Returns the response length, or
    /// 0 for PDUs that get no response (commands, confirmations).
    fn att_request(&mut self, req: &[u8], rsp: &mut [u8]) -> usize {
        if req.is_empty() {
            return 0;
        }
        let op = req[0];
        match op {
            // Exchange MTU: we stay at the default.
            0x02 => {
                rsp[0] = 0x03;
                rsp[1..3].copy_from_slice(&(ATT_MTU as u16).to_le_bytes());
                3
            }
            // Find Information: (handle, 16-bit type) pairs.
            0x04 if req.len() >= 5 => {
                let (start, end) = (le16(&req[1..]), le16(&req[3..]));
                let mut n = 2;
                for &(h, ty) in ATTRS.iter() {
                    if h < start || h > end {
                        continue;
                    }
                    if n + 4 > ATT_MTU {
                        break;
                    }
                    rsp[n..n + 2].copy_from_slice(&h.to_le_bytes());
                    rsp[n + 2..n + 4].copy_from_slice(&ty.to_le_bytes());
                    n += 4;
                }
                if n == 2 {
                    return Self::att_error(rsp, op, start, E_ATTR_NOT_FOUND);
                }
                rsp[0] = 0x05;
                rsp[1] = 0x01; // format: 16-bit UUIDs
                n
            }
            // Find By Type Value: primary-service-by-UUID lookup.
            0x06 if req.len() >= 7 => {
                let (start, end) = (le16(&req[1..]), le16(&req[3..]));
                let ty = le16(&req[5..]);
                let val = &req[7..];
                let mut n = 1;
                if ty == 0x2800 {
                    for &(h, aty) in ATTRS.iter() {
                        if h < start || h > end || aty != 0x2800 {
                            continue;
                        }
                        let mut v = [0u8; 4];
                        let vl = self.attr_value(h, &mut v);
                        if val != &v[..vl] || n + 4 > ATT_MTU {
                            continue;
                        }
                        rsp[n..n + 2].copy_from_slice(&h.to_le_bytes());
                        rsp[n + 2..n + 4].copy_from_slice(&group_end(h).to_le_bytes());
                        n += 4;
                    }
                }
                if n == 1 {
                    return Self::att_error(rsp, op, start, E_ATTR_NOT_FOUND);
                }
                rsp[0] = 0x07;
                n
            }
            // Read By Type: characteristic discovery and short reads.
            0x08 if req.len() >= 7 => {
                let (start, end) = (le16(&req[1..]), le16(&req[3..]));
                if req.len() != 7 {
                    // 128-bit type: nothing in this database matches.
                    return Self::att_error(rsp, op, start, E_ATTR_NOT_FOUND);
                }
                let ty = le16(&req[5..]);
                let mut n = 2;
                let mut each = 0usize;
                for &(h, aty) in ATTRS.iter() {
                    if h < start || h > end || aty != ty {
                        continue;
                    }
                    let mut v = [0u8; ATT_MTU];
                    let vl = self.attr_value(h, &mut v);
                    if each == 0 {
                        each = vl;
                    }
                    // Entries in one response must share a size.
                    if vl != each || n + 2 + vl > ATT_MTU {
                        break;
                    }
                    rsp[n..n + 2].copy_from_slice(&h.to_le_bytes());
                    rsp[n + 2..n + 2 + vl].copy_from_slice(&v[..vl]);
                    n += 2 + vl;
                }
                if n == 2 {
                    return Self::att_error(rsp, op, start, E_ATTR_NOT_FOUND);
                }
                rsp[0] = 0x09;
                rsp[1] = (2 + each) as u8;
                n
            }
            // Read By Group Type: primary service discovery.
            0x10 if req.len() >= 7 => {
                let (start, end) = (le16(&req[1..]), le16(&req[3..]));
                if req.len() != 7 || le16(&req[5..]) != 0x2800 {
                    return Self::att_error(rsp, op, start, E_UNSUPPORTED_GROUP_TYPE);
                }
                let mut n = 2;
                for &(h, aty) in ATTRS.iter() {
                    if h < start || h > end || aty != 0x2800 {
                        continue;
                    }
                    if n + 6 > ATT_MTU {
                        break;
                    }
                    let mut v = [0u8; 4];
                    let vl = self.attr_value(h, &mut v);
                    rsp[n..n + 2].copy_from_slice(&h.to_le_bytes());
                    rsp[n + 2..n + 4].copy_from_slice(&group_end(h).to_le_bytes());
                    rsp[n + 4..n + 4 + vl].copy_from_slice(&v[..vl]);
                    n += 4 + vl;
                }
                if n == 2 {
                    return Self::att_error(rsp, op, start, E_ATTR_NOT_FOUND);
                }
                rsp[0] = 0x11;
                rsp[1] = 6; // 16-bit services only
                n
            }
            // Read
            0x0A if req.len() >= 3 => {
                let h = le16(&req[1..]);
                if !(1..=H_LAST).contains(&h) {
                    return Self::att_error(rsp, op, h, E_INVALID_HANDLE);
                }
                let mut v = [0u8; ATT_MTU];
                let vl = self.attr_value(h, &mut v);
                let vl = vl.min(ATT_MTU - 1);
                rsp[0] = 0x0B;
                rsp[1..1 + vl].copy_from_slice(&v[..vl]);
                1 + vl
            }
            // Read Blob: every value here fits a plain read, so only
            // offset 0 is ever valid.
            0x0C if req.len() >= 5 => {
                let h = le16(&req[1..]);
                let off = le16(&req[3..]) as usize;
                if !(1..=H_LAST).contains(&h) {
                    return Self::att_error(rsp, op, h, E_INVALID_HANDLE);
                }
                let mut v = [0u8; ATT_MTU];
                let vl = self.attr_value(h, &mut v);
                if off > vl {
                    return Self::att_error(rsp, op, h, E_INVALID_OFFSET);
                }
                rsp[0] = 0x0D;
                rsp[1..1 + vl - off].copy_from_slice(&v[off..vl]);
                1 + vl - off
            }
            // Write Request: the CCCD is the only writable attribute.
            0x12 if req.len() >= 3 => {
                let h = le16(&req[1..]);
                if h != H_BATT_CCCD {
                    let code = if (1..=H_LAST).contains(&h) {
                        E_WRITE_NOT_PERMITTED
                    } else {
                        E_INVALID_HANDLE
                    };
                    return Self::att_error(rsp, op, h, code);
                }
                if req.len() >= 5 {
                    self.cccd = le16(&req[3..]);
                }
                rsp[0] = 0x13;
                1
            }
            // Write Command: same target, no response either way.
            0x52 if req.len() >= 5 => {
                if le16(&req[1..]) == H_BATT_CCCD {
                    self.cccd = le16(&req[3..]);
                }
                0
            }
            // Confirmations and unknown commands get silence...
            0x1E => 0,
            o if o & 0x40 != 0 => 0,
            // ...unknown requests get the proper refusal.
            _ => Self::att_error(rsp, op, 0, E_REQUEST_NOT_SUPPORTED),
        }
    }
}
