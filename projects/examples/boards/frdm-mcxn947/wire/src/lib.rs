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
pub const KIND_MODEL: u8 = 4;
pub const KIND_MODEL_ACK: u8 = 5;

/// Windows go to this port on the board.
pub const PORT_WINDOW: u16 = 7700;
/// Beacons are broadcast to this port.
pub const PORT_BEACON: u16 = 7702;

/// Axes per sample a window may carry: one (a single-axis recording,
/// which is what the chosen dataset provides) or three.
pub const AXES_MAX: u8 = 3;
/// Sample bytes that fit one datagram beside the header: `samples *
/// axes` may not exceed it (1440 single-axis samples, or 480 by three).
pub const MAX_SAMPLE_BYTES: usize = 1440;
pub const WINDOW_HEADER_LEN: usize = 24;
pub const VERDICT_LEN: usize = 36;
pub const BEACON_LEN: usize = 28;

/// The classes, as the bearing dataset names its seeded faults.
pub const CLASS_NORMAL: u8 = 0;
pub const CLASS_OUTER_RACE: u8 = 1;
pub const CLASS_INNER_RACE: u8 = 2;
pub const CLASS_ROLLING_ELEMENT: u8 = 3;
pub const CLASS_UNKNOWN: u8 = 255;
pub const CLASS_NAMES: [&str; 4] = ["normal", "outer race", "inner race", "rolling element"];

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

/// A window's header; the samples follow it, `samples * axes` signed
/// bytes interleaved per sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub axes: u8,
    pub label: u8,
    pub seq: u32,
    pub rate_hz: u16,
    pub samples: u16,
    /// The model's input scale in millionths.
    pub scale_micro: u32,
    pub zero_point: i8,
    /// Source shaft speed in units of 10 rpm; information only.
    pub speed: u8,
}

impl Window {
    /// The whole datagram's length for this header.
    pub fn datagram_len(&self) -> usize {
        WINDOW_HEADER_LEN + self.samples as usize * self.axes as usize
    }

    /// Write the header; the caller appends the samples.
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        if out.len() < WINDOW_HEADER_LEN || self.axes == 0 || self.axes > AXES_MAX || self.datagram_len() > WINDOW_HEADER_LEN + MAX_SAMPLE_BYTES {
            return None;
        }
        common(out, KIND_WINDOW);
        out[6] = self.axes;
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
    /// exactly `samples * axes` bytes.
    pub fn decode(buf: &[u8]) -> Option<(Window, &[u8])> {
        if kind(buf)? != KIND_WINDOW || buf.len() < WINDOW_HEADER_LEN || buf[6] == 0 || buf[6] > AXES_MAX {
            return None;
        }
        let w = Window {
            axes: buf[6],
            label: buf[7],
            seq: get32(&buf[8..]),
            rate_hz: get16(&buf[12..]),
            samples: get16(&buf[14..]),
            scale_micro: get32(&buf[16..]),
            zero_point: buf[20] as i8,
            speed: buf[21],
        };
        if w.datagram_len() > WINDOW_HEADER_LEN + MAX_SAMPLE_BYTES || buf.len() != w.datagram_len() {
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
        let w = Window { axes: 3, label: 2, seq: 77, rate_hz: 5000, samples: 4, scale_micro: 3922, zero_point: -128, speed: 50 };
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
        let w = Window { axes: 3, label: 0, seq: 1, rate_hz: 5000, samples: 4, scale_micro: 1, zero_point: 0, speed: 0 };
        let mut buf = [0u8; WINDOW_HEADER_LEN + 11];
        w.encode(&mut buf).unwrap();
        assert!(Window::decode(&buf).is_none());
        let too_many = Window { samples: 481, ..w };
        assert!(too_many.encode(&mut [0u8; 64]).is_none());
        let one_axis_full = Window { axes: 1, samples: 1440, ..w };
        assert_eq!(one_axis_full.encode(&mut [0u8; 64]), Some(WINDOW_HEADER_LEN));
        let one_axis_over = Window { axes: 1, samples: 1441, ..w };
        assert!(one_axis_over.encode(&mut [0u8; 64]).is_none());
        let no_axes = Window { axes: 0, ..w };
        assert!(no_axes.encode(&mut [0u8; 64]).is_none());
        // A single-axis window, as the dataset's recordings are.
        let one = Window { axes: 1, samples: 3, ..w };
        let mut b = [0u8; WINDOW_HEADER_LEN + 3];
        one.encode(&mut b).unwrap();
        assert_eq!(Window::decode(&b).unwrap().0.axes, 1);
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

/// The LED rules over verdicts, as `docs/plan-npu-demo.md` fixes them:
/// blue until 8 windows have been classified since the stream began
/// (or since a gap of more than 5 seconds), so the eighth verdict is
/// the first that can change it; a verdict is confident at 180 of 255;
/// green when at least 3 of the last 5 verdicts are normal and
/// confident; red when all of the last 5 are the same fault class and
/// confident (a persistent fault); yellow otherwise (an intermittent
/// fault, an unsure verdict, a gap); a state is left after windows
/// that disagree with it, 10 in a row for red, 5 for the others, and
/// goes to what the last of them wanted. Shared with the host so a
/// page can predict the LED.
pub mod rules {
    use super::*;

    pub const CALIBRATION_WINDOWS: u32 = 8;
    pub const CONFIDENT: u8 = 180;
    pub const MAJORITY_OF: usize = 5;
    /// Disagreeing windows in a row before a state is left.
    pub const CHANGE_AFTER: u32 = 5;
    /// Red is left more slowly: a fault should not blink away.
    pub const RED_TO_GREEN_AFTER: u32 = 10;
    pub const RESTART_GAP_MS: u32 = 5000;
    /// Confidence per step of margin between the top two scores, set
    /// from the held-out runs of 16 September 2026: the fault classes
    /// answer with margins of five and more, but three quarters of the
    /// right verdicts on the healthy record sit at two or three steps
    /// (its rival is the faintest fault), so two steps (1.7 logits at
    /// the model's output scale) reach the bar of 180, and the
    /// majority-of-five and the hysteresis absorb the wrong verdicts
    /// that pass it.
    pub const CONFIDENCE_PER_STEP: i32 = 90;

    /// The verdict's confidence from its four scores: the margin
    /// between the top two, scaled and clamped.
    pub fn confidence(scores: &[i8; 4]) -> u8 {
        let mut top = i32::MIN;
        let mut second = i32::MIN;
        for &s in scores {
            let s = s as i32;
            if s > top {
                second = top;
                top = s;
            } else if s > second {
                second = s;
            }
        }
        ((top - second) * CONFIDENCE_PER_STEP).clamp(0, 255) as u8
    }

    pub fn class_of(scores: &[i8; 4]) -> u8 {
        let mut best = 0;
        for k in 1..4 {
            if scores[k] > scores[best] {
                best = k;
            }
        }
        best as u8
    }

    /// The machine's state as the LED shows it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct State {
        led: u8,
        /// Verdicts since the stream began or restarted.
        seen: u32,
        /// The last five (class, confident) verdicts, newest last.
        recent: [(u8, bool); MAJORITY_OF],
        /// Windows in a row that wanted something other than the LED.
        disagree: u32,
    }

    impl State {
        pub const fn new() -> Self {
            State { led: LED_BLUE, seen: 0, recent: [(CLASS_UNKNOWN, false); MAJORITY_OF], disagree: 0 }
        }

        pub fn led(&self) -> u8 {
            self.led
        }

        pub fn calibrating(&self) -> bool {
            self.seen < CALIBRATION_WINDOWS
        }

        /// The stream stopped for longer than the restart gap: back to
        /// calibrating.
        pub fn restart(&mut self) {
            *self = State::new();
        }

        /// What the last five verdicts ask for: green, red or yellow.
        fn wanted(&self, gap: bool) -> u8 {
            if gap {
                return LED_YELLOW;
            }
            let mut count = [0u8; 4];
            for &(class, confident) in &self.recent {
                if confident && (class as usize) < 4 {
                    count[class as usize] += 1;
                }
            }
            let majority = (MAJORITY_OF / 2 + 1) as u8;
            if count[1..].iter().any(|&c| c as usize == MAJORITY_OF) {
                LED_RED
            } else if count[CLASS_NORMAL as usize] >= majority {
                LED_GREEN
            } else {
                LED_YELLOW
            }
        }

        /// One verdict: its class and confidence, and whether a
        /// sequence gap was seen in the last five windows. Returns the
        /// LED state after it.
        pub fn push(&mut self, class: u8, confidence: u8, gap: bool) -> u8 {
            self.recent.copy_within(1.., 0);
            self.recent[MAJORITY_OF - 1] = (class, confidence >= CONFIDENT);
            self.seen = self.seen.saturating_add(1);
            if self.calibrating() {
                self.led = LED_BLUE;
                return self.led;
            }
            let wanted = self.wanted(gap);
            if wanted == self.led {
                self.disagree = 0;
                return self.led;
            }
            self.disagree = self.disagree.saturating_add(1);
            let needed = match self.led {
                LED_BLUE => 1,
                LED_RED => RED_TO_GREEN_AFTER,
                _ => CHANGE_AFTER,
            };
            if self.disagree >= needed {
                self.led = wanted;
                self.disagree = 0;
            }
            self.led
        }
    }

    impl Default for State {
        fn default() -> Self {
            State::new()
        }
    }
}

#[cfg(test)]
mod rule_tests {
    use super::rules::*;
    use super::*;

    #[test]
    fn confidence_is_the_margin_between_the_top_two() {
        assert_eq!(confidence(&[20, 50, 38, 62]), 255);
        assert_eq!(confidence(&[0, 1, 0, 0]), 90);
        assert_eq!(confidence(&[0, 2, 0, 0]), 180);
        assert_eq!(confidence(&[0, 5, 0, 0]), 255);
        assert_eq!(confidence(&[10, 10, 10, 10]), 0);
        assert_eq!(confidence(&[-100, 100, 0, 0]), 255);
        assert_eq!(class_of(&[20, 50, 38, 62]), 3);
    }

    #[test]
    fn blue_until_eight_then_green_on_confident_normals() {
        let mut s = State::new();
        for i in 0..7 {
            assert_eq!(s.push(CLASS_NORMAL, 255, false), LED_BLUE, "window {i}");
            assert!(s.calibrating());
        }
        // The eighth verdict completes the calibration and may change it.
        assert_eq!(s.push(CLASS_NORMAL, 255, false), LED_GREEN);
        assert!(!s.calibrating());
    }

    #[test]
    fn red_needs_five_in_a_row_and_leaving_it_takes_ten() {
        let mut s = State::new();
        for _ in 0..9 {
            s.push(CLASS_NORMAL, 255, false);
        }
        assert_eq!(s.led(), LED_GREEN);
        // Faults start: green is wanted while three normals remain (two
        // faults), yellow from the third fault, red once all five are
        // faults; green is left after five disagreeing windows, at the
        // seventh, to what that window wants, which is red by then.
        let mut leds = Vec::new();
        for _ in 0..8 {
            leds.push(s.push(CLASS_INNER_RACE, 255, false));
        }
        assert_eq!(leds, vec![LED_GREEN, LED_GREEN, LED_GREEN, LED_GREEN, LED_GREEN, LED_GREEN, LED_RED, LED_RED]);
        // Back to normal: every window disagrees with red from the first
        // normal; red is left after ten, to green (three normals of five
        // by then).
        let mut greens = 0;
        for i in 0..20 {
            if s.push(CLASS_NORMAL, 255, false) == LED_GREEN {
                greens = i + 1;
                break;
            }
        }
        assert_eq!(greens, 10);
    }

    #[test]
    fn faint_faults_and_gaps_are_yellow() {
        let mut s = State::new();
        for _ in 0..9 {
            s.push(CLASS_NORMAL, 255, false);
        }
        for _ in 0..8 {
            s.push(CLASS_OUTER_RACE, 100, false);
        }
        assert_eq!(s.led(), LED_YELLOW);
        // An intermittent fault, two windows in five, is a warning too.
        let mut u = State::new();
        for _ in 0..9 {
            u.push(CLASS_NORMAL, 255, false);
        }
        for i in 0..20 {
            u.push(if i % 5 < 2 { CLASS_OUTER_RACE } else { CLASS_NORMAL }, 255, false);
        }
        assert_ne!(u.led(), LED_RED);
        for i in 0..20 {
            u.push(if i % 5 < 3 { CLASS_OUTER_RACE } else { CLASS_NORMAL }, 255, false);
        }
        assert_eq!(u.led(), LED_YELLOW);
        let mut t = State::new();
        for _ in 0..9 {
            t.push(CLASS_NORMAL, 255, false);
        }
        for _ in 0..5 {
            t.push(CLASS_NORMAL, 255, true);
        }
        assert_eq!(t.led(), LED_YELLOW);
        t.restart();
        assert!(t.calibrating());
        assert_eq!(t.led(), LED_BLUE);
    }
}

/// The model as a file (`/model` on the board's root filesystem) and
/// the datagrams that put it there. The file is a 32-byte header, the
/// compiler's sequencer program, then the weights; the board loads it
/// into RAM at start and whenever it changes, and falls back to the
/// model built into the image when there is none.
pub mod model_file {
    use super::{get16, get32, put16, put32};

    pub const MAGIC: u32 = 0x4D59_4854; // "THYM"
    pub const VERSION: u16 = 1;
    pub const HEADER_LEN: usize = 32;
    /// Uploads go to the window port; the kind tells them apart.
    pub const PORT: u16 = super::PORT_WINDOW;
    /// Upload datagrams: a chunk of the file at an offset, the commit
    /// once every chunk is in, or a request to remove the file.
    pub const KIND_CHUNK: u8 = 1;
    pub const KIND_COMMIT: u8 = 2;
    pub const KIND_REMOVE: u8 = 3;
    pub const UPLOAD_HEADER_LEN: usize = 16;
    pub const CHUNK_MAX: usize = 512;
    pub const ACK_LEN: usize = 16;
    /// Ack statuses.
    pub const OK: u8 = 0;
    pub const ERR_ORDER: u8 = 1;
    pub const ERR_WRITE: u8 = 2;
    pub const ERR_SUM: u8 = 3;
    pub const ERR_BAD: u8 = 4;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Header {
        pub window: u16,
        pub classes: u8,
        pub program_len: u32,
        pub weights_len: u32,
        /// The scratch the program needs (the compiler's `scratchSize`).
        pub scratch: u32,
    }

    impl Header {
        pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
            if out.len() < HEADER_LEN {
                return None;
            }
            out[..HEADER_LEN].fill(0);
            put32(&mut out[0..], MAGIC);
            put16(&mut out[4..], VERSION);
            put16(&mut out[6..], self.window);
            out[8] = self.classes;
            put32(&mut out[12..], self.program_len);
            put32(&mut out[16..], self.weights_len);
            put32(&mut out[20..], self.scratch);
            Some(HEADER_LEN)
        }

        pub fn decode(buf: &[u8]) -> Option<Header> {
            if buf.len() < HEADER_LEN || get32(buf) != MAGIC || get16(&buf[4..]) != VERSION {
                return None;
            }
            Some(Header { window: get16(&buf[6..]), classes: buf[8], program_len: get32(&buf[12..]), weights_len: get32(&buf[16..]), scratch: get32(&buf[20..]) })
        }

        pub fn file_len(&self) -> usize {
            HEADER_LEN + self.program_len as usize + self.weights_len as usize
        }
    }

    /// A simple sum over the file's bytes, carried by the commit.
    pub fn checksum(bytes: &[u8]) -> u32 {
        bytes.iter().fold(0u32, |a, &b| a.wrapping_mul(31).wrapping_add(b as u32))
    }

    /// An upload datagram's header: kind, offset, total length, and for
    /// the commit the checksum; the chunk's bytes follow.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Upload {
        pub kind: u8,
        pub offset: u32,
        pub total: u32,
        pub sum: u32,
    }

    impl Upload {
        pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
            if out.len() < UPLOAD_HEADER_LEN {
                return None;
            }
            super::common(out, super::KIND_MODEL);
            out[6] = self.kind;
            put32(&mut out[8..], self.offset);
            put32(&mut out[12..], self.total);
            // The checksum rides in the window's slot of a commit.
            if self.kind == KIND_COMMIT {
                put32(&mut out[8..], self.sum);
            }
            Some(UPLOAD_HEADER_LEN)
        }

        pub fn decode(buf: &[u8]) -> Option<(Upload, &[u8])> {
            if super::kind(buf)? != super::KIND_MODEL || buf.len() < UPLOAD_HEADER_LEN {
                return None;
            }
            let kind = buf[6];
            let (offset, sum) = if kind == KIND_COMMIT { (0, get32(&buf[8..])) } else { (get32(&buf[8..]), 0) };
            let u = Upload { kind, offset, total: get32(&buf[12..]), sum };
            if u.kind == KIND_CHUNK && buf.len() - UPLOAD_HEADER_LEN > CHUNK_MAX {
                return None;
            }
            Some((u, &buf[UPLOAD_HEADER_LEN..]))
        }
    }

    /// The board's answer to an upload datagram: the offset it now
    /// expects, and a status.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Ack {
        pub status: u8,
        pub expected: u32,
    }

    impl Ack {
        pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
            if out.len() < ACK_LEN {
                return None;
            }
            super::common(out, super::KIND_MODEL_ACK);
            out[6] = self.status;
            put32(&mut out[8..], self.expected);
            put32(&mut out[12..], 0);
            Some(ACK_LEN)
        }

        pub fn decode(buf: &[u8]) -> Option<Ack> {
            if super::kind(buf)? != super::KIND_MODEL_ACK || buf.len() < ACK_LEN {
                return None;
            }
            Some(Ack { status: buf[6], expected: get32(&buf[8..]) })
        }
    }
}

#[cfg(test)]
mod model_file_tests {
    use super::model_file::*;

    #[test]
    fn the_header_and_the_upload_datagrams_round_trip() {
        let h = Header { window: 960, classes: 4, program_len: 2592, weights_len: 7372, scratch: 2880 };
        let mut b = [0u8; HEADER_LEN];
        h.encode(&mut b).unwrap();
        assert_eq!(Header::decode(&b), Some(h));
        assert_eq!(h.file_len(), 32 + 2592 + 7372);
        let u = Upload { kind: KIND_CHUNK, offset: 1024, total: 9996, sum: 0 };
        let mut d = [0u8; UPLOAD_HEADER_LEN + 3];
        u.encode(&mut d).unwrap();
        d[UPLOAD_HEADER_LEN..].copy_from_slice(&[7, 8, 9]);
        let (back, body) = Upload::decode(&d).unwrap();
        assert_eq!(back, u);
        assert_eq!(body, &[7, 8, 9]);
        let c = Upload { kind: KIND_COMMIT, offset: 0, total: 9996, sum: checksum(&[1, 2, 3]) };
        let mut e = [0u8; UPLOAD_HEADER_LEN];
        c.encode(&mut e).unwrap();
        assert_eq!(Upload::decode(&e).unwrap().0, c);
        let a = Ack { status: ERR_ORDER, expected: 2048 };
        let mut f = [0u8; ACK_LEN];
        a.encode(&mut f).unwrap();
        assert_eq!(Ack::decode(&f), Some(a));
    }
}
