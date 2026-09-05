//! The validation suite's transcript: the machine-readable lines the
//! suite prints on a board and `xtask test` reads back over a console
//! that drops bytes. Encode and parse live together here, so a change
//! to the grammar is one change; the suite (a `no_std` image) and the
//! harness (a host program) both compile this crate.
//!
//! Three line shapes:
//!
//! ```text
//! TEST 032 mutex-priority-inheritance PASS
//! TEST 018 sched-guard-recovery FAIL <detail>
//! SUITE END pass=71 fail=1 total=72
//! SUITE FAILS 00000000.00000000.00000000.00040000
//! ```
//!
//! The FAILS line is the verdicts again as a 128-bit mask of failing
//! ids, most significant word first: one short line survives a lossy
//! console far better than seventy long ones.

#![no_std]

#[cfg(test)]
extern crate std;

use core::fmt;

/// Test ids stay below this; the mask has one bit per id.
pub const MAX_ID: u32 = 128;

pub const END_PREFIX: &str = "SUITE END pass=";
pub const FAILS_PREFIX: &str = "SUITE FAILS ";

/// One test's verdict line, ready to print.
pub fn verdict<'a>(id: u32, name: &'a str, ok: bool, detail: fmt::Arguments<'a>) -> impl fmt::Display + 'a {
    struct V<'a>(u32, &'a str, bool, fmt::Arguments<'a>);
    impl fmt::Display for V<'_> {
        fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
            if self.2 {
                write!(f, "TEST {:03} {} PASS", self.0, self.1)
            } else {
                write!(f, "TEST {:03} {} FAIL {}", self.0, self.1, self.3)
            }
        }
    }
    V(id, name, ok, detail)
}

/// The failing ids, one bit each. Word 0 holds ids 0..32.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FailMask([u32; 4]);

impl FailMask {
    pub const fn new() -> Self {
        Self([0; 4])
    }

    /// From the four words as the suite keeps them (word 0 = ids 0..32).
    pub const fn from_words(words: [u32; 4]) -> Self {
        Self(words)
    }

    pub fn set(&mut self, id: u32) {
        if id < MAX_ID {
            self.0[(id / 32) as usize] |= 1 << (id % 32);
        }
    }

    pub fn is_set(&self, id: u32) -> bool {
        id < MAX_ID && self.0[(id / 32) as usize] >> (id % 32) & 1 != 0
    }

    pub fn is_empty(&self) -> bool {
        self.0 == [0; 4]
    }

    /// The failing ids, ascending.
    pub fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        (0..MAX_ID).filter(move |&id| self.is_set(id))
    }

    /// Parse the hex part of a FAILS line (`w3.w2.w1.w0`).
    pub fn parse(hex: &str) -> Option<Self> {
        let mut words = [0u32; 4];
        let mut n = 0;
        for w in hex.trim().split('.') {
            if n == 4 {
                return None;
            }
            words[3 - n] = u32::from_str_radix(w, 16).ok()?;
            n += 1;
        }
        (n == 4).then_some(Self(words))
    }
}

impl fmt::Display for FailMask {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "{FAILS_PREFIX}{:08x}.{:08x}.{:08x}.{:08x}",
            self.0[3], self.0[2], self.0[1], self.0[0]
        )
    }
}

/// The END line's counts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Summary {
    pub pass: u32,
    pub fail: u32,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{END_PREFIX}{} fail={} total={}", self.pass, self.fail, self.pass + self.fail)
    }
}

/// True once the transcript holds a complete FAILS line: the suite
/// prints it last, so this is "the run is over".
pub fn finished(text: &str) -> bool {
    match text.rfind(FAILS_PREFIX) {
        Some(i) => text[i..].contains('\n'),
        None => false,
    }
}

/// What a transcript says about the run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Outcome {
    pub pass: u32,
    pub fail: u32,
    pub total: u32,
    /// The failing ids, when a clean FAILS line survived.
    pub failed: Option<FailMask>,
}

fn num(s: &str) -> Option<(u32, &str)> {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let n = s[..end].parse().ok()?;
    Some((n, &s[end..]))
}

/// Extract the verdict: needs a clean END line, and trusts a clean
/// FAILS line for the ids. Reads the LAST of each, so a transcript
/// holding several runs reports the latest.
pub fn parse(text: &str) -> Option<Outcome> {
    let end = text.rfind(END_PREFIX)?;
    let tail = &text[end + END_PREFIX.len()..];
    let (pass, tail) = num(tail)?;
    let tail = tail.strip_prefix(" fail=")?;
    let (fail, tail) = num(tail)?;
    let tail = tail.strip_prefix(" total=")?;
    let (total, _) = num(tail)?;
    let failed = text
        .rfind(FAILS_PREFIX)
        .and_then(|i| text[i + FAILS_PREFIX.len()..].lines().next())
        .and_then(FailMask::parse);
    Some(Outcome { pass, fail, total, failed })
}

impl fmt::Display for Outcome {
    /// The harness's one-line verdict: `PASS 72/72`, or `FAIL 1 of 72
    /// (ids 18)` when the mask survived, `FAIL 1 of 72` when it did not.
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.fail == 0 {
            return write!(f, "PASS {}/{}", self.pass, self.total);
        }
        write!(f, "FAIL {} of {}", self.fail, self.total)?;
        if let Some(mask) = self.failed.filter(|m| !m.is_empty()) {
            write!(f, " (ids ")?;
            for (n, id) in mask.ids().enumerate() {
                write!(f, "{}{id}", if n > 0 { "," } else { "" })?;
            }
            write!(f, ")")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::format;
    use std::string::ToString;
    use std::vec::Vec;

    #[test]
    fn verdict_lines_are_the_ones_the_docs_show() {
        assert_eq!(verdict(32, "mutex-priority-inheritance", true, format_args!("")).to_string(),
            "TEST 032 mutex-priority-inheritance PASS");
        assert_eq!(verdict(18, "sched-guard-recovery", false, format_args!("no fault at {:#x}", 0x20)).to_string(),
            "TEST 018 sched-guard-recovery FAIL no fault at 0x20");
    }

    #[test]
    fn the_fail_mask_round_trips_at_every_word_edge() {
        let mut m = FailMask::new();
        for id in [0, 31, 32, 63, 64, 127] {
            m.set(id);
        }
        m.set(128); // out of range: ignored, never a panic
        let line = m.to_string();
        assert_eq!(line, "SUITE FAILS 80000000.00000001.80000001.80000001");
        let back = FailMask::parse(line.strip_prefix(FAILS_PREFIX).unwrap()).unwrap();
        assert_eq!(back, m);
        assert_eq!(back.ids().collect::<Vec<_>>(), [0, 31, 32, 63, 64, 127]);
        assert!(FailMask::parse("00000000.00000000.00000000").is_none(), "three words is a torn line");
        assert!(FailMask::parse("zz.0.0.0").is_none());
    }

    #[test]
    fn a_clean_transcript_parses_to_pass() {
        let text = format!("noise\n{}\n{}\n", Summary { pass: 72, fail: 0 }, FailMask::new());
        assert!(finished(&text));
        let o = parse(&text).unwrap();
        assert_eq!((o.pass, o.fail, o.total), (72, 0, 72));
        assert_eq!(o.to_string(), "PASS 72/72");
    }

    #[test]
    fn a_failing_run_names_its_ids() {
        let mut m = FailMask::new();
        m.set(18);
        m.set(107);
        let text = format!("{}\n{}\n", Summary { pass: 70, fail: 2 }, m);
        assert_eq!(parse(&text).unwrap().to_string(), "FAIL 2 of 72 (ids 18,107)");
    }

    #[test]
    fn dropped_bytes_take_the_ids_but_not_the_verdict() {
        // The DISCO's VCP drops bytes: a torn FAILS line loses the ids,
        // and the verdict still comes from the END line.
        let text = "TEST 001 x PASS\nSUITE END pass=71 fail=1 total=72\nSUITE FAILS 0000000.00000000.00040000\n";
        let o = parse(text).unwrap();
        assert_eq!(o.failed, None);
        assert_eq!(o.to_string(), "FAIL 1 of 72");
        assert!(finished(text), "torn or not, the last line arrived");
        assert!(!finished("SUITE END pass=1 fail=0 total=1\nSUITE FAILS 00000000."), "still printing");
    }

    #[test]
    fn several_runs_report_the_last_one() {
        let first = format!("{}\n{}\n", Summary { pass: 70, fail: 2 }, FailMask::from_words([1, 0, 0, 0]));
        let second = format!("{}\n{}\n", Summary { pass: 72, fail: 0 }, FailMask::new());
        let o = parse(&format!("{first}{second}")).unwrap();
        assert_eq!(o.to_string(), "PASS 72/72");
    }
}
