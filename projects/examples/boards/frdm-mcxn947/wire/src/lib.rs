//! The NPU demo's wire format, shared by the board and the host tool:
//! a window of samples one way, a verdict the other, and a beacon.
//! Little-endian, no floats, fixed layouts, as
//! `docs/plan-npu-demo.md` defines them. A zero-dependency leaf so the
//! bare-metal image and the host binary parse the same bytes with the
//! same code. Host-tested: `cargo test -p thyra-npu-demo-wire`.

#![cfg_attr(not(test), no_std)]

pub const MAGIC: u32 = 0x5659_4854; // "THYV"
pub const VERSION: u8 = 1;
pub const KIND_WINDOW: u8 = 1;
pub const KIND_VERDICT: u8 = 2;
pub const KIND_BEACON: u8 = 3;

/// Windows go to this port on the board.
pub const PORT_WINDOW: u16 = 7700;
/// Beacons are broadcast to this port.
pub const PORT_BEACON: u16 = 7702;

pub const AXES: u8 = 3;
/// Samples per axis that fit one datagram, with the header.
pub const MAX_SAMPLES: u16 = 480;
pub const WINDOW_HEADER_LEN: usize = 24;
pub const VERDICT_LEN: usize = 36;
pub const BEACON_LEN: usize = 28;

pub const CLASS_NORMAL: u8 = 0;
pub const CLASS_CRACKING: u8 = 1;
pub const CLASS_OFFSET_PULLEY: u8 = 2;
pub const CLASS_WEAR: u8 = 3;
pub const CLASS_UNKNOWN: u8 = 255;

pub const LED_BLUE: u8 = 0;
pub const LED_GREEN: u8 = 1;
pub const LED_YELLOW: u8 = 2;
pub const LED_RED: u8 = 3;

/// Verdict flags.
pub const FLAG_GAP: u8 = 1 << 0;
pub const FLAG_CALIBRATING: u8 = 1 << 1;

fn put16(b: &mut [u8], v: u16) {
    b[..2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], v: u32) {
    b[..4].copy_from_slice(&v.to_le_bytes());
}
fn get16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
fn get32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn common(out: &mut [u8], kind: u8) {
    put32(&mut out[0..], MAGIC);
    out[4] = VERSION;
    out[5] = kind;
    out[6] = 0;
    out[7] = 0;
}

/// Checks magic and version and returns the kind.
pub fn kind(buf: &[u8]) -> Option<u8> {
    if buf.len() < 8 || get32(buf) != MAGIC || buf[4] != VERSION {
        return None;
    }
    Some(buf[5])
}

/// A window's header; the samples follow it, `samples * AXES` signed
/// bytes interleaved per sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub label: u8,
    pub seq: u32,
    pub rate_hz: u16,
    pub samples: u16,
    /// The model's input scale in millionths.
    pub scale_micro: u32,
    pub zero_point: i8,
    /// Source speed in units of 10 rpm above 1000; information only.
    pub speed: u8,
}

impl Window {
    /// The whole datagram's length for this header.
    pub fn datagram_len(&self) -> usize {
        WINDOW_HEADER_LEN + self.samples as usize * AXES as usize
    }

    /// Write the header; the caller appends the samples.
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        if out.len() < WINDOW_HEADER_LEN || self.samples > MAX_SAMPLES {
            return None;
        }
        common(out, KIND_WINDOW);
        out[6] = AXES;
        out[7] = self.label;
        put32(&mut out[8..], self.seq);
        put16(&mut out[12..], self.rate_hz);
        put16(&mut out[14..], self.samples);
        put32(&mut out[16..], self.scale_micro);
        out[20] = self.zero_point as u8;
        out[21] = self.speed;
        out[22] = 0;
        out[23] = 0;
        Some(WINDOW_HEADER_LEN)
    }

    /// Parse a datagram: the header and the sample block, which must be
    /// exactly `samples * AXES` bytes.
    pub fn decode(buf: &[u8]) -> Option<(Window, &[u8])> {
        if kind(buf)? != KIND_WINDOW || buf.len() < WINDOW_HEADER_LEN || buf[6] != AXES {
            return None;
        }
        let w = Window {
            label: buf[7],
            seq: get32(&buf[8..]),
            rate_hz: get16(&buf[12..]),
            samples: get16(&buf[14..]),
            scale_micro: get32(&buf[16..]),
            zero_point: buf[20] as i8,
            speed: buf[21],
        };
        if w.samples > MAX_SAMPLES || buf.len() != w.datagram_len() {
            return None;
        }
        Some((w, &buf[WINDOW_HEADER_LEN..]))
    }
}

/// The board's answer to one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub seq: u32,
    pub class: u8,
    pub confidence: u8,
    pub led: u8,
    pub flags: u8,
    pub npu_us: u32,
    pub seen: u32,
    pub dropped: u32,
    pub scores: [i16; 4],
}

impl Verdict {
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        if out.len() < VERDICT_LEN {
            return None;
        }
        common(out, KIND_VERDICT);
        put32(&mut out[8..], self.seq);
        out[12] = self.class;
        out[13] = self.confidence;
        out[14] = self.led;
        out[15] = self.flags;
        put32(&mut out[16..], self.npu_us);
        put32(&mut out[20..], self.seen);
        put32(&mut out[24..], self.dropped);
        for (i, s) in self.scores.iter().enumerate() {
            put16(&mut out[28 + 2 * i..], *s as u16);
        }
        Some(VERDICT_LEN)
    }

    pub fn decode(buf: &[u8]) -> Option<Verdict> {
        if kind(buf)? != KIND_VERDICT || buf.len() < VERDICT_LEN {
            return None;
        }
        let mut scores = [0i16; 4];
        for (i, s) in scores.iter_mut().enumerate() {
            *s = get16(&buf[28 + 2 * i..]) as i16;
        }
        Some(Verdict {
            seq: get32(&buf[8..]),
            class: buf[12],
            confidence: buf[13],
            led: buf[14],
            flags: buf[15],
            npu_us: get32(&buf[16..]),
            seen: get32(&buf[20..]),
            dropped: get32(&buf[24..]),
            scores,
        })
    }
}

/// The board announcing itself, once a second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Beacon {
    pub ip: [u8; 4],
    pub led: u8,
    pub uptime_s: u32,
    pub seen: u32,
    pub dropped: u32,
}

impl Beacon {
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        if out.len() < BEACON_LEN {
            return None;
        }
        common(out, KIND_BEACON);
        out[8..12].copy_from_slice(&self.ip);
        out[12] = self.led;
        out[13] = 0;
        out[14] = 0;
        out[15] = 0;
        put32(&mut out[16..], self.uptime_s);
        put32(&mut out[20..], self.seen);
        put32(&mut out[24..], self.dropped);
        Some(BEACON_LEN)
    }

    pub fn decode(buf: &[u8]) -> Option<Beacon> {
        if kind(buf)? != KIND_BEACON || buf.len() < BEACON_LEN {
            return None;
        }
        Some(Beacon {
            ip: [buf[8], buf[9], buf[10], buf[11]],
            led: buf[12],
            uptime_s: get32(&buf[16..]),
            seen: get32(&buf[20..]),
            dropped: get32(&buf[24..]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_round_trips_with_its_samples() {
        let w = Window { label: 2, seq: 77, rate_hz: 679, samples: 4, scale_micro: 3922, zero_point: -128, speed: 30 };
        let mut buf = [0u8; WINDOW_HEADER_LEN + 12];
        assert_eq!(w.encode(&mut buf), Some(WINDOW_HEADER_LEN));
        buf[WINDOW_HEADER_LEN..].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        let (back, samples) = Window::decode(&buf).unwrap();
        assert_eq!(back, w);
        assert_eq!(samples.len(), 12);
        assert_eq!(samples[11], 12);
    }

    #[test]
    fn a_window_with_the_wrong_length_is_refused() {
        let w = Window { label: 0, seq: 1, rate_hz: 679, samples: 4, scale_micro: 1, zero_point: 0, speed: 0 };
        let mut buf = [0u8; WINDOW_HEADER_LEN + 11];
        w.encode(&mut buf).unwrap();
        assert!(Window::decode(&buf).is_none());
        let too_many = Window { samples: MAX_SAMPLES + 1, ..w };
        assert!(too_many.encode(&mut [0u8; 64]).is_none());
    }

    #[test]
    fn a_verdict_and_a_beacon_round_trip() {
        let v = Verdict { seq: 9, class: 3, confidence: 200, led: LED_RED, flags: FLAG_GAP, npu_us: 223, seen: 10, dropped: 1, scores: [-5, 3, 120, -30000] };
        let mut b = [0u8; VERDICT_LEN];
        v.encode(&mut b).unwrap();
        assert_eq!(Verdict::decode(&b), Some(v));
        let k = Beacon { ip: [192, 168, 1, 7], led: LED_BLUE, uptime_s: 42, seen: 0, dropped: 0 };
        let mut c = [0u8; BEACON_LEN];
        k.encode(&mut c).unwrap();
        assert_eq!(Beacon::decode(&c), Some(k));
        assert_eq!(kind(&b), Some(KIND_VERDICT));
        assert_eq!(kind(&[0u8; 8]), None);
    }
}
