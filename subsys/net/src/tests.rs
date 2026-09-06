//! Host tests: the TCP client against a scripted peer. The fake
//! `EthDevice` records every frame the stack sends and lets a peer
//! closure answer it, so a handshake or a retransmit plays out without
//! a wire. Time is a per-thread counter that advances on every read,
//! so every wait in the stack terminates on its own and parallel test
//! threads cannot burn each other's timeouts.

use super::*;
use core::cell::RefCell;
use core::cell::Cell;
use std::boxed::Box;
use std::collections::VecDeque;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

const US_MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
const PEER_MAC: [u8; 6] = [2, 0, 0, 0, 0, 2];
const US: Ip = [10, 0, 0, 1];
const PEER: Ip = [10, 0, 0, 2];
const PEER_ISN: u32 = 1000;
const PORT: u16 = 80;

std::thread_local! {
    static NOW: Cell<u32> = const { Cell::new(0) };
}
fn now_ms() -> u32 {
    NOW.with(|t| {
        let v = t.get();
        t.set(v.wrapping_add(1));
        v
    })
}
fn sleep_ms(ms: u32) {
    NOW.with(|t| t.set(t.get().wrapping_add(ms)));
}

/// A TCP segment as the tests see one, whichever direction.
#[derive(Debug, Clone)]
struct Seg {
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: Vec<u8>,
}

fn parse(frame: &[u8]) -> Option<Seg> {
    if frame.len() < 34 || be16(&frame[12..]) != ET_IP || frame[23] != 6 {
        return None;
    }
    let l4 = 14 + ((frame[14] & 0xF) as usize) * 4;
    let doff = ((frame[l4 + 12] >> 4) as usize) * 4;
    let total = be16(&frame[16..]) as usize + 14;
    Some(Seg {
        sport: be16(&frame[l4..]),
        dport: be16(&frame[l4 + 2..]),
        seq: be32(&frame[l4 + 4..]),
        ack: be32(&frame[l4 + 8..]),
        flags: frame[l4 + 13],
        payload: frame[l4 + doff..total].to_vec(),
    })
}

/// A frame from the peer to us.
fn tcp_frame(sport: u16, dport: u16, seq: u32, ack: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut t = vec![0u8; 20 + payload.len()];
    put16(&mut t[0..], sport);
    put16(&mut t[2..], dport);
    put32(&mut t[4..], seq);
    put32(&mut t[8..], ack);
    t[12] = 5 << 4;
    t[13] = flags;
    put16(&mut t[14..], 8760);
    t[20..].copy_from_slice(payload);
    let mut f = vec![0u8; 34 + t.len()];
    f[0..6].copy_from_slice(&US_MAC);
    f[6..12].copy_from_slice(&PEER_MAC);
    put16(&mut f[12..], ET_IP);
    f[14] = 0x45;
    put16(&mut f[16..], (20 + t.len()) as u16);
    f[22] = 64;
    f[23] = 6;
    f[26..30].copy_from_slice(&PEER);
    f[30..34].copy_from_slice(&US);
    f[34..].copy_from_slice(&t);
    f
}

fn arp_reply() -> Vec<u8> {
    let mut f = vec![0u8; 42];
    f[0..6].copy_from_slice(&US_MAC);
    f[6..12].copy_from_slice(&PEER_MAC);
    put16(&mut f[12..], ET_ARP);
    put16(&mut f[14..], 1);
    put16(&mut f[16..], ET_IP);
    f[18] = 6;
    f[19] = 4;
    put16(&mut f[20..], 2);
    f[22..28].copy_from_slice(&PEER_MAC);
    f[28..32].copy_from_slice(&PEER);
    f[32..38].copy_from_slice(&US_MAC);
    f[38..42].copy_from_slice(&US);
    f
}

type Peer = Box<dyn FnMut(&Seg) -> Vec<Vec<u8>>>;

struct Wire {
    inbound: VecDeque<Vec<u8>>,
    sent: Vec<Vec<u8>>,
    peer: Peer,
}

struct Fake(Rc<RefCell<Wire>>);

impl EthDevice for Fake {
    fn send(&mut self, frame: &[u8]) -> bool {
        let mut w = self.0.borrow_mut();
        w.sent.push(frame.to_vec());
        if be16(&frame[12..]) == ET_ARP && be16(&frame[20..]) == 1 {
            w.inbound.push_back(arp_reply());
        } else if let Some(seg) = parse(frame) {
            let replies = (w.peer)(&seg);
            w.inbound.extend(replies);
        }
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        let f = self.0.borrow_mut().inbound.pop_front()?;
        let n = f.len().min(out.len());
        out[..n].copy_from_slice(&f[..n]);
        Some(n)
    }
}

/// A peer that completes handshakes and otherwise stays silent.
fn handshaking_peer() -> Peer {
    Box::new(|seg: &Seg| {
        if seg.flags & SYN != 0 {
            vec![tcp_frame(seg.dport, seg.sport, PEER_ISN, seg.seq.wrapping_add(1), SYN | ACK, &[])]
        } else {
            vec![]
        }
    })
}

fn netif(peer: Peer) -> (Netif<Fake>, Rc<RefCell<Wire>>) {
    let wire = Rc::new(RefCell::new(Wire { inbound: VecDeque::new(), sent: Vec::new(), peer }));
    let rx: &'static mut [u8; RX_LEN] = Box::leak(Box::new([0; RX_LEN]));
    let tx: &'static mut [u8; TX_LEN] = Box::leak(Box::new([0; TX_LEN]));
    let mut n = Netif::new(Fake(wire.clone()), US_MAC, rx, tx, now_ms, sleep_ms);
    n.set_addr_for_test(US, [255, 255, 255, 0]);
    (n, wire)
}

fn connected(peer: Peer) -> (Netif<Fake>, Rc<RefCell<Wire>>, TcpConn) {
    let (mut n, wire) = netif(peer);
    let c = n.tcp_connect(PEER, PORT).expect("handshake");
    wire.borrow_mut().sent.clear();
    (n, wire, c)
}

fn sent_segs(wire: &Rc<RefCell<Wire>>) -> Vec<Seg> {
    wire.borrow().sent.iter().filter_map(|f| parse(f)).collect()
}

fn deliver(wire: &Rc<RefCell<Wire>>, c: &TcpConn, seq: u32, flags: u8, payload: &[u8]) {
    wire.borrow_mut().inbound.push_back(tcp_frame(PORT, c.sport, seq, c.snd_nxt, flags, payload));
}

#[test]
fn connect_completes_the_three_way_handshake() {
    let (mut n, wire) = netif(handshaking_peer());
    let c = n.tcp_connect(PEER, PORT).expect("handshake");
    let segs = sent_segs(&wire);
    assert_eq!(segs.len(), 2, "SYN then ACK: {segs:?}");
    assert_eq!(segs[0].flags, SYN);
    assert_eq!(segs[1].flags, ACK);
    assert_eq!(segs[1].ack, PEER_ISN + 1);
    assert_eq!(segs[1].seq, segs[0].seq + 1);
    assert_eq!(c.rcv_nxt, PEER_ISN + 1);
}

#[test]
fn a_reset_refuses_the_connection() {
    let (mut n, _wire) = netif(Box::new(|seg: &Seg| {
        vec![tcp_frame(seg.dport, seg.sport, 0, seg.seq.wrapping_add(1), RST | ACK, &[])]
    }));
    assert_eq!(n.tcp_connect(PEER, PORT).err(), Some("connection refused (RST)"));
}

#[test]
fn recv_delivers_in_order_data_already_acknowledged() {
    let (mut n, wire, mut c) = connected(handshaking_peer());
    deliver(&wire, &c, PEER_ISN + 1, PSH | ACK, b"hello");
    let p = n.tcp_recv(&mut c, 100).expect("data");
    assert_eq!(n.payload(&p), b"hello");
    let segs = sent_segs(&wire);
    assert_eq!(segs.len(), 1, "exactly one ACK: {segs:?}");
    assert_eq!(segs[0].flags, ACK);
    assert_eq!(segs[0].ack, PEER_ISN + 6, "acknowledges every byte");
    assert_eq!(c.rcv_nxt, PEER_ISN + 6);
}

#[test]
fn an_out_of_order_segment_is_reacknowledged_not_delivered() {
    let (mut n, wire, mut c) = connected(handshaking_peer());
    deliver(&wire, &c, PEER_ISN + 101, PSH | ACK, b"late");
    deliver(&wire, &c, PEER_ISN + 1, PSH | ACK, b"first");
    let p = n.tcp_recv(&mut c, 100).expect("the in-order one");
    assert_eq!(n.payload(&p), b"first");
    let segs = sent_segs(&wire);
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[0].ack, PEER_ISN + 1, "the gap is answered with where we are");
    assert_eq!(segs[1].ack, PEER_ISN + 6);
}

#[test]
fn a_bare_ack_is_not_data() {
    let (mut n, wire, mut c) = connected(handshaking_peer());
    deliver(&wire, &c, PEER_ISN + 1, ACK, &[]);
    assert_eq!(n.tcp_recv(&mut c, 50).err(), Some(TcpEnd::Timeout));
    assert!(sent_segs(&wire).is_empty(), "no ACK for an ACK");
}

#[test]
fn fin_ends_the_stream_after_it_is_acknowledged() {
    let (mut n, wire, mut c) = connected(handshaking_peer());
    deliver(&wire, &c, PEER_ISN + 1, FIN | ACK, &[]);
    assert_eq!(n.tcp_recv(&mut c, 100).err(), Some(TcpEnd::Fin));
    let segs = sent_segs(&wire);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].ack, PEER_ISN + 2, "the FIN takes a sequence number");
    assert_eq!(n.tcp_recv(&mut c, 100).err(), Some(TcpEnd::Fin), "and stays ended");
}

#[test]
fn fin_riding_on_data_is_reported_after_the_data() {
    let (mut n, wire, mut c) = connected(handshaking_peer());
    deliver(&wire, &c, PEER_ISN + 1, FIN | PSH | ACK, b"bye");
    let p = n.tcp_recv(&mut c, 100).expect("the data first");
    assert_eq!(n.payload(&p), b"bye");
    assert_eq!(n.tcp_recv(&mut c, 100).err(), Some(TcpEnd::Fin));
    assert_eq!(sent_segs(&wire).len(), 1, "one ACK covers data and FIN");
    assert_eq!(sent_segs(&wire)[0].ack, PEER_ISN + 5);
}

#[test]
fn a_reset_ends_the_stream() {
    let (mut n, wire, mut c) = connected(handshaking_peer());
    deliver(&wire, &c, PEER_ISN + 1, RST, &[]);
    assert_eq!(n.tcp_recv(&mut c, 100).err(), Some(TcpEnd::Reset));
    assert!(sent_segs(&wire).is_empty());
}

#[test]
fn the_deadline_ends_a_silent_stream_as_timeout() {
    let (mut n, _wire, mut c) = connected(handshaking_peer());
    let t0 = now_ms();
    assert_eq!(n.tcp_recv(&mut c, 200).err(), Some(TcpEnd::Timeout));
    assert!(now_ms().wrapping_sub(t0) >= 200, "the wait lasted the timeout");
}

#[test]
fn send_all_retransmits_and_succeeds_on_the_late_ack() {
    let pushes = Rc::new(RefCell::new(0u32));
    let seen = pushes.clone();
    let peer: Peer = Box::new(move |seg: &Seg| {
        if seg.flags & SYN != 0 {
            return vec![tcp_frame(seg.dport, seg.sport, PEER_ISN, seg.seq.wrapping_add(1), SYN | ACK, &[])];
        }
        if seg.flags & PSH != 0 {
            *seen.borrow_mut() += 1;
            if *seen.borrow() == 2 {
                let end = seg.seq.wrapping_add(seg.payload.len() as u32);
                return vec![tcp_frame(seg.dport, seg.sport, PEER_ISN + 1, end, ACK, &[])];
            }
        }
        vec![]
    });
    let (mut n, wire, mut c) = connected(peer);
    assert_eq!(n.tcp_send_all(&mut c, b"GET / HTTP/1.0\r\n\r\n"), Ok(()));
    let pushes = sent_segs(&wire).into_iter().filter(|s| s.flags & PSH != 0).count();
    assert_eq!(pushes, 2, "one retransmit before the ACK came");
    assert_eq!(c.snd_nxt, sent_segs(&wire)[0].seq + 18);
}
