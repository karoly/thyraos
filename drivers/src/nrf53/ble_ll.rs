//! BLE link layer for the nRF5340 network core: the timing half.
//! Everything with a deadline lives here; everything with a meaning
//! lives in `thyra_net::ble`.
//!
//! The 150 us inter-frame turnaround is not met by software at all:
//! the radio's DISABLED->TXEN/RXEN shortcuts plus the TIFS register
//! make the hardware ramp the opposite direction and hold START until
//! exactly 150 us after the previous packet. Software's only deadline
//! is to have PACKETPTR (and the front-end switched over) before that
//! START, which leaves roughly 140 us, about nine thousand cycles at
//! 64 MHz, for a dozen loads and stores. Those windows run with
//! interrupts off; between connection events the task sleeps like any
//! other and the kernel is none the wiser.
//!
//! Time comes from TIMER0 run as a free 1 MHz 32-bit counter (wraps
//! every 71 minutes; all math is wrapping-relative). Anchor points
//! are captured at the ADDRESS event, 40 us into a packet (preamble
//! plus access address at 1 Mbit), and the receive window is widened
//! by the clock-accuracy budget both sides declared plus a little
//! polling slack.

use thyra_hal::dt::MmioNode;
use thyra_net::ble::{self, ConnParams, ConnUpdate, ChannelSel, Host, MapUpdate, Pdu, TxQueue};

use super::radio::{
    Radio, CRCSTATUS, EVENTS_ADDRESS, EVENTS_DISABLED, PACKETPTR, SHORTS, SHORT_DISABLED_RXEN,
    SHORT_DISABLED_TXEN, SHORT_END_DISABLE, SHORT_READY_START, TASKS_DISABLE, TASKS_RXEN,
    TASKS_TXEN,
};

// TIMER register offsets.
const T_TASKS_START: usize = 0x000;
const T_TASKS_CLEAR: usize = 0x00C;
const T_TASKS_CAPTURE0: usize = 0x040;
const T_MODE: usize = 0x504;
const T_BITMODE: usize = 0x508;
const T_PRESCALER: usize = 0x510;
const T_CC0: usize = 0x540;

/// Free-running 1 MHz microsecond clock (TIMER base rate 16 MHz,
/// prescaler 2^4).
pub struct MicroTimer {
    base: usize,
}

impl MicroTimer {
    pub fn up(t: &MmioNode) -> MicroTimer {
        let w = |off: usize, v: u32| unsafe {
            core::ptr::write_volatile((t.base + off) as *mut u32, v)
        };
        w(T_MODE, 0); // timer, not counter
        w(T_BITMODE, 3); // 32 bit
        w(T_PRESCALER, 4);
        w(T_TASKS_CLEAR, 1);
        w(T_TASKS_START, 1);
        MicroTimer { base: t.base }
    }

    pub fn now(&self) -> u32 {
        unsafe {
            core::ptr::write_volatile((self.base + T_TASKS_CAPTURE0) as *mut u32, 1);
            core::ptr::read_volatile((self.base + T_CC0) as *const u32)
        }
    }
}

/// Microseconds from `from` to `to` on the wrapping clock, negative
/// when `to` is in the past.
fn delta(to: u32, from: u32) -> i32 {
    to.wrapping_sub(from) as i32
}

// Preamble (8 bits) + access address (32 bits) at 1 Mbit: the gap
// between a packet's first bit (the anchor point) and its ADDRESS
// event.
const ADDR_LAG_US: u32 = 40;

/// Receive ramp-up ceiling in the default (compatibility) ramp mode.
const RX_RAMP_US: u32 = 140;

/// Both sides' worst-case sleep-clock inaccuracy in parts per million:
/// the initiator declares its own in CONNECT_IND (500 ppm ceiling; we
/// just budget the ceiling instead of decoding the field) and our
/// crystal-derived timer is comfortably inside 50.
const SCA_PPM: u32 = 550;

/// Exchanges allowed inside one connection event, bounding how long
/// interrupts stay off (roughly 600 us per exchange).
const MAX_EXCHANGES: u32 = 6;

/// Received data payloads collected during one connection event, for
/// protocol processing after the radio is quiet.
struct EventRx {
    n: usize,
    pdus: [(u8, u8, [u8; ble::LL_PAYLOAD_MAX]); MAX_EXCHANGES as usize],
}

/// One established (or establishing) connection's timing state.
pub struct Link {
    csel: ChannelSel,
    interval_us: u32,
    timeout_us: u32,
    evt: u16,
    sn: u8,
    nesn: u8,
    inflight: Option<Pdu>,
    /// Expected time of the next anchor point (packet start).
    expect: u32,
    /// One-shot widening for a transmit window (connection setup or a
    /// parameter update); zero once the window's first packet lands.
    window_us: u32,
    missed: u32,
    last_rx: u32,
    established: bool,
    pending_update: Option<ConnUpdate>,
    pending_map: Option<MapUpdate>,
}

/// Why a connection ended.
#[derive(Clone, Copy, PartialEq)]
pub enum ConnEnd {
    /// Peer asked (LL_TERMINATE_IND).
    Terminated,
    /// Supervision timeout: nothing heard for too long.
    Lost,
    /// A control instant was already in the past, an unrecoverable
    /// desync by definition.
    Desynced,
}

impl Link {
    /// State for a fresh connection. `connect_end` is the timer stamp
    /// of CONNECT_IND's last bit; the first transmit window opens
    /// 1.25 ms plus the offset after it.
    pub fn new(p: &ConnParams, connect_end: u32) -> Link {
        Link {
            csel: ChannelSel::new(p.ch_map, p.hop),
            interval_us: p.interval as u32 * 1250,
            timeout_us: p.timeout as u32 * 10_000,
            evt: 0,
            sn: 0,
            nesn: 0,
            inflight: None,
            expect: connect_end
                .wrapping_add(1250)
                .wrapping_add(p.win_offset as u32 * 1250),
            window_us: p.win_size as u32 * 1250 + 500,
            missed: 0,
            last_rx: connect_end,
            established: false,
            pending_update: None,
            pending_map: None,
        }
    }

    /// Extra listening slack for the current expectation: the mutual
    /// clock-drift budget over however many intervals have gone
    /// unheard, plus polling jitter.
    fn widen_us(&self) -> u32 {
        (self.interval_us as u64 * SCA_PPM as u64 * (self.missed as u64 + 1) / 1_000_000) as u32
            + 50
    }

    /// When the receiver should be armed for the coming event: early
    /// enough that after the ramp-up it is listening before the
    /// fastest legal master transmits.
    pub fn open_at(&self) -> u32 {
        self.expect.wrapping_sub(self.widen_us() + RX_RAMP_US + 20)
    }
}

/// The link-layer engine: radio, microsecond clock, and the packet
/// buffers EasyDMA works from.
pub struct BleLl {
    pub radio: Radio,
    pub timer: MicroTimer,
    addr: [u8; 6],
    rx: [u8; 48],
    tx: [u8; 2 + ble::LL_PAYLOAD_MAX],
}

/// Outcome of one advertising cycle.
pub enum AdvOutcome {
    Idle,
    /// A valid CONNECT_IND for us: parameters plus the timer stamp of
    /// its last bit.
    Connect(ConnParams, u32),
}

/// Outcome of one connection event.
pub enum EventOutcome {
    Alive,
    End(ConnEnd),
}

impl BleLl {
    pub fn new(radio: Radio, timer: MicroTimer, addr: [u8; 6]) -> BleLl {
        BleLl { radio, timer, addr, rx: [0; 48], tx: [0; 2 + ble::LL_PAYLOAD_MAX] }
    }

    fn wait_event(&self, off: usize, deadline: u32) -> bool {
        while self.radio.r(off) == 0 {
            if delta(deadline, self.timer.now()) < 0 {
                return false;
            }
        }
        true
    }

    /// Abort whatever the shortcut chain is doing and leave the radio
    /// DISABLED with no shortcuts armed and the front end quiet.
    fn quiesce(&self) {
        self.radio.w(SHORTS, 0);
        self.radio.w(EVENTS_DISABLED, 0);
        self.radio.w(TASKS_DISABLE, 1);
        while self.radio.r(EVENTS_DISABLED) == 0 {}
        self.radio.w(EVENTS_DISABLED, 0);
        self.radio.pa(false);
        self.radio.lna(false);
    }

    // ---- advertising ----

    /// Advertise once on each primary channel and listen after each
    /// transmit for a scanner or an initiator. SCAN_REQs are answered
    /// in-line by the hardware turnaround; a CONNECT_IND ends the
    /// cycle immediately.
    pub fn advertise_cycle(&mut self, adv: &[u8], scan_rsp: &[u8]) -> AdvOutcome {
        self.radio.set_access(ble::ADV_AA, ble::ADV_CRC_INIT);
        for ch in [37u8, 38, 39] {
            self.radio.set_channel(ch, ble::ch_freq(ch));
            let got = thyra_kernel::sched::with_irqs_off(|_| self.adv_channel(adv, scan_rsp));
            if let Some((p, t_end)) = got {
                return AdvOutcome::Connect(p, t_end);
            }
        }
        AdvOutcome::Idle
    }

    fn adv_channel(&mut self, adv: &[u8], scan_rsp: &[u8]) -> Option<(ConnParams, u32)> {
        let r = &self.radio;
        r.w(EVENTS_DISABLED, 0);
        r.w(EVENTS_ADDRESS, 0);
        // Transmit the advertisement, hardware-turning into RX after.
        r.w(SHORTS, SHORT_READY_START | SHORT_END_DISABLE | SHORT_DISABLED_RXEN);
        r.w(PACKETPTR, adv.as_ptr() as u32);
        r.pa(true);
        r.w(TASKS_TXEN, 1);
        let t0 = self.timer.now();
        if !self.wait_event(EVENTS_DISABLED, t0.wrapping_add(2000)) {
            self.quiesce();
            return None;
        }
        let t_txend = self.timer.now();
        r.w(EVENTS_DISABLED, 0);
        // RX is ramping via the shortcut. Swap the front end over and
        // pre-arm the next turnaround: if what arrives is a SCAN_REQ,
        // the response transmit is already chained; anything else
        // gets the chain broken below.
        r.pa(false);
        r.lna(true);
        r.w(PACKETPTR, self.rx.as_ptr() as u32);
        r.w(SHORTS, SHORT_READY_START | SHORT_END_DISABLE | SHORT_DISABLED_TXEN);
        // A responding scanner's packet starts 150 us after ours ends.
        if !self.wait_event(EVENTS_ADDRESS, t_txend.wrapping_add(450)) {
            self.quiesce();
            return None;
        }
        let t_addr = self.timer.now();
        // Longest legal reply here is CONNECT_IND: 39 bytes on air
        // after the address, 312 us.
        if !self.wait_event(EVENTS_DISABLED, t_addr.wrapping_add(500)) {
            self.quiesce();
            return None;
        }
        r.w(EVENTS_DISABLED, 0);
        let crc_ok = r.r(CRCSTATUS) == 1;
        let ty = self.rx[0] & 0x0F;
        let len = self.rx[1];
        // The TXEN shortcut has already fired; the radio is ramping
        // toward a transmit that only a SCAN_REQ deserves.
        if crc_ok && ty == 0x03 && len == 12 && self.rx[8..14] == self.addr {
            r.lna(false);
            r.pa(true);
            r.w(PACKETPTR, scan_rsp.as_ptr() as u32);
            r.w(SHORTS, SHORT_READY_START | SHORT_END_DISABLE);
            if self.wait_event(EVENTS_DISABLED, t_addr.wrapping_add(2000)) {
                r.w(EVENTS_DISABLED, 0);
            }
            r.pa(false);
            return None;
        }
        self.quiesce();
        if crc_ok && ty == 0x05 {
            if let Some(p) = ble::parse_connect_ind(&self.rx[..36], &self.addr) {
                // Last bit: header (2) + payload (34) + CRC (3) bytes
                // follow the access address, 8 us each at 1 Mbit.
                let t_end = t_addr.wrapping_add((2 + 34 + 3) * 8);
                return Some((p, t_end));
            }
        }
        None
    }

    // ---- connection events ----

    /// Run one connection event: listen at the anchor, exchange
    /// packets with the hardware turnaround, then do protocol work.
    /// The caller sleeps until shortly before [`Link::open_at`] and
    /// calls this; it spins the final stretch.
    pub fn conn_event(
        &mut self,
        l: &mut Link,
        host: &mut Host,
        txq: &mut TxQueue,
    ) -> EventOutcome {
        // Control procedures land here from the host; apply them at
        // their instant, before this event's channel is computed.
        if let Some(u) = host.conn_update.take() {
            l.pending_update = Some(u);
        }
        if let Some(m) = host.map_update.take() {
            l.pending_map = Some(m);
        }
        if let Some(m) = l.pending_map {
            let due = m.instant.wrapping_sub(l.evt);
            if due == 0 {
                l.csel.set_map(m.map);
                l.pending_map = None;
            } else if due > 0x7FFF {
                return EventOutcome::End(ConnEnd::Desynced);
            }
        }
        if let Some(u) = l.pending_update {
            let due = u.instant.wrapping_sub(l.evt);
            if due == 0 {
                // The new transmit window opens relative to where this
                // event's anchor would have been. Widen generously and
                // let the first packet resync the clock.
                l.expect = l.expect.wrapping_add(u.win_offset as u32 * 1250);
                l.window_us = u.win_size as u32 * 1250 + 1750;
                l.interval_us = u.interval as u32 * 1250;
                l.timeout_us = u.timeout as u32 * 10_000;
                l.established = false;
                l.last_rx = self.timer.now();
                l.pending_update = None;
            } else if due > 0x7FFF {
                return EventOutcome::End(ConnEnd::Desynced);
            }
        }

        let ch = l.csel.next();
        self.radio.set_channel(ch, ble::ch_freq(ch));

        // Approach the window with interrupts on; only the final
        // stretch (and the event itself) runs with them off, so the
        // kernel tick loses at most that sliver.
        let open = l.open_at();
        while delta(open, self.timer.now()) > 150 {}

        let mut evrx = EventRx { n: 0, pdus: [(0, 0, [0; ble::LL_PAYLOAD_MAX]); MAX_EXCHANGES as usize] };
        let anchored =
            thyra_kernel::sched::with_irqs_off(|_| self.conn_exchanges(l, txq, &mut evrx));

        l.evt = l.evt.wrapping_add(1);
        match anchored {
            Some((anchor, heard)) => {
                l.expect = anchor.wrapping_add(l.interval_us);
                l.window_us = 0;
                l.missed = 0;
                // Only a CRC-clean packet proves the peer is alive;
                // an address match alone re-anchors the clock but must
                // not hold off the supervision timeout.
                if heard {
                    l.last_rx = anchor;
                    l.established = true;
                }
            }
            None => {
                l.expect = l.expect.wrapping_add(l.interval_us);
                l.missed += 1;
            }
        }

        // Protocol work, radio quiet, interrupts back on.
        for i in 0..evrx.n {
            let (llid, len, ref data) = evrx.pdus[i];
            host.on_pdu(llid, &data[..len as usize], txq);
        }
        if host.disconnect {
            return EventOutcome::End(ConnEnd::Terminated);
        }
        // Supervision: an unestablished link gets six intervals to
        // produce its first packet, an established one the negotiated
        // timeout.
        let limit = if l.established { l.timeout_us } else { 6 * l.interval_us };
        if delta(self.timer.now(), l.last_rx) as u32 > limit {
            return EventOutcome::End(ConnEnd::Lost);
        }
        EventOutcome::Alive
    }

    /// The interrupt-off core of a connection event. Returns the
    /// anchor timestamp if the access address was seen, and whether
    /// any packet in the event also passed CRC.
    fn conn_exchanges(
        &mut self,
        l: &mut Link,
        txq: &mut TxQueue,
        evrx: &mut EventRx,
    ) -> Option<(u32, bool)> {
        // Final approach to the window open point.
        let open = l.open_at();
        while delta(open, self.timer.now()) > 0 {}

        let r = &self.radio;
        r.w(EVENTS_DISABLED, 0);
        r.w(EVENTS_ADDRESS, 0);
        r.w(SHORTS, SHORT_READY_START | SHORT_END_DISABLE | SHORT_DISABLED_TXEN);
        r.w(PACKETPTR, self.rx.as_ptr() as u32);
        r.lna(true);
        r.w(TASKS_RXEN, 1);

        let close = l
            .expect
            .wrapping_add(l.window_us + l.widen_us() + ADDR_LAG_US + 60);
        if !self.wait_event(EVENTS_ADDRESS, close) {
            self.quiesce();
            return None;
        }
        let anchor = self.timer.now().wrapping_sub(ADDR_LAG_US);

        let mut heard = false;
        let mut exchanges = 0u32;
        loop {
            // Packet body after the address: at most 32 bytes
            // (header + 27 + CRC), 256 us.
            let t = self.timer.now();
            if !self.wait_event(EVENTS_DISABLED, t.wrapping_add(400)) {
                self.quiesce();
                break;
            }
            let r = &self.radio;
            r.w(EVENTS_DISABLED, 0);
            // The transmit ramp is already running; front end follows.
            r.lna(false);
            r.pa(true);

            let crc_ok = r.r(CRCSTATUS) == 1;
            heard |= crc_ok;
            let mut peer_md = false;
            if crc_ok {
                let hdr = self.rx[0];
                let len = self.rx[1] as usize;
                peer_md = hdr & 0x10 != 0;
                if (hdr >> 3) & 1 == l.nesn {
                    // New payload from the peer's point of view.
                    l.nesn ^= 1;
                    let llid = hdr & 3;
                    if (llid != 1 || len > 0) && len <= ble::LL_PAYLOAD_MAX && evrx.n < evrx.pdus.len() {
                        let slot = &mut evrx.pdus[evrx.n];
                        slot.0 = llid;
                        slot.1 = len as u8;
                        slot.2[..len].copy_from_slice(&self.rx[2..2 + len]);
                        evrx.n += 1;
                    }
                }
                if (hdr >> 2) & 1 != l.sn {
                    // Our previous packet is acknowledged.
                    l.sn ^= 1;
                    l.inflight = None;
                }
            }

            // Choose the response: resend an unacknowledged payload,
            // else dequeue, else an empty PDU.
            if l.inflight.is_none() {
                l.inflight = txq.pop();
            }
            let our_md = !txq.is_empty();
            let (llid, len) = match &l.inflight {
                Some(p) => {
                    self.tx[2..2 + p.len as usize].copy_from_slice(&p.data[..p.len as usize]);
                    (p.llid, p.len)
                }
                None => (1, 0),
            };
            self.tx[0] = llid | (l.nesn << 2) | (l.sn << 3) | ((our_md as u8) << 4);
            self.tx[1] = len;

            exchanges += 1;
            let cont = crc_ok && (peer_md || our_md) && exchanges < MAX_EXCHANGES;
            let r = &self.radio;
            r.w(PACKETPTR, self.tx.as_ptr() as u32);
            r.w(
                SHORTS,
                SHORT_READY_START
                    | SHORT_END_DISABLE
                    | if cont { SHORT_DISABLED_RXEN } else { 0 },
            );

            // Our transmit: turnaround wait, ramp, up to 256 us of air.
            let t = self.timer.now();
            if !self.wait_event(EVENTS_DISABLED, t.wrapping_add(700)) {
                self.quiesce();
                break;
            }
            r.w(EVENTS_DISABLED, 0);
            r.pa(false);
            if !cont {
                r.w(SHORTS, 0);
                r.lna(false);
                break;
            }
            // Receive ramp is chained; catch the next packet.
            r.w(PACKETPTR, self.rx.as_ptr() as u32);
            r.w(EVENTS_ADDRESS, 0);
            r.w(SHORTS, SHORT_READY_START | SHORT_END_DISABLE | SHORT_DISABLED_TXEN);
            r.lna(true);
            let t = self.timer.now();
            if !self.wait_event(EVENTS_ADDRESS, t.wrapping_add(400)) {
                self.quiesce();
                break;
            }
        }
        Some((anchor, heard))
    }
}
