//! What makes this machine this one.
//!
//! Several things want a number that is this board's and no other
//! board's: a MAC address, so two of them can share a segment; a
//! hostname; a serial in a listing. Where that number comes from is
//! the part's business and differs wildly. The STM32H7 has a die
//! serial at a fixed address. The MCXN947 has none at all, and its
//! board answers with the serial of the flash chip soldered to it.
//! Another part has nothing anywhere.
//!
//! So the kernel holds the policy and the part supplies the fact. An
//! image registers a source at boot; anything that wants an identity
//! asks here, and is told both the answer and how good it is. That
//! second half matters: "the same every reboot and unique to this
//! board" and "invented a moment ago" are different promises, and a
//! caller that cannot tell them apart will make the wrong one.
//!
//! The last resort, for a part with nothing to offer, is stirred from
//! the jitter this boot happened to have. It is weak and says so: two
//! identical boards running identical code do not differ nearly as
//! much as anyone would like. It exists so such a board still comes up
//! and is diagnosable, not so it can be relied on.

use crate::hook::AtomicHook;

/// How much an identity can be trusted, which decides what may be
/// promised about anything derived from it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// Read out of this part or something soldered to it. The same
    /// every boot, and different on the next board.
    Board,
    /// A constant compiled into the image, because the part has no
    /// number to read. Stable across reboots, but every board of this
    /// type answers alike, so two on one segment will collide.
    Model,
    /// Invented this boot, because there was nothing else. It differs
    /// after a reset, and two identical boards may well agree.
    Invented,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Board => "this board's own serial",
            Source::Model => "a constant for this board type, same on every one of them",
            Source::Invented => "invented this boot, changes on reset",
        }
    }

    /// Whether the same answer comes back after a reset.
    pub fn stable(self) -> bool {
        self != Source::Invented
    }

    /// Whether two of these boards on one segment get different
    /// answers.
    pub fn unique(self) -> bool {
        self == Source::Board
    }
}

/// Fills `out` with bytes that identify this machine and returns how
/// many, with how far they can be trusted, or `None` when this part
/// and board have nothing to offer at all.
pub type IdSource = fn(out: &mut [u8; 16]) -> Option<(usize, Source)>;

static ID_SOURCE: AtomicHook<IdSource> = AtomicHook::new();

/// Register where this image's identity comes from. Called once at
/// boot by whoever knows: often the chip image, and otherwise the
/// board, whose own soldered-on parts may carry the better number.
pub fn set_id_source(f: IdSource) {
    ID_SOURCE.set(f);
}

/// This machine's identity bytes and how good they are, falling back
/// to invention when nothing better is registered. Never empty.
pub fn id(out: &mut [u8; 16]) -> (usize, Source) {
    if let Some(f) = ID_SOURCE.get() {
        if let Some((n, source)) = f(out) {
            if n > 0 {
                return (n, source);
            }
        }
    }
    (invent(out), Source::Invented)
}

/// A locally-administered unicast MAC address for this machine, and
/// where it came from.
///
/// Locally administered because the project owns no address block: bit
/// 1 of the first byte says so, and bit 0 clear says unicast. The rest
/// is a hash of the identity, which spreads a serial's few differing
/// bits across all the room an address has.
pub fn mac_address() -> ([u8; 6], Source) {
    let mut buf = [0u8; 16];
    let (n, source) = id(&mut buf);
    let h = fnv1a(&buf[..n]);
    (
        [
            0x02, // locally administered, unicast
            0x7A, // "z" for ThyraOS
            (h >> 32) as u8,
            (h >> 24) as u8,
            (h >> 16) as u8,
            (h >> 8) as u8,
        ],
        source,
    )
}

/// A 64-bit FNV-1a: small, no table, and all this has to do is spread
/// a handful of unique bytes over the ones an address has room for.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

/// Eight bytes of whatever this boot's timing happened to be. Sampled
/// once and remembered, so an address does not change under a caller
/// that asks twice. Held as two words because the small cores this
/// runs on have no 64-bit atomic.
fn invent(out: &mut [u8; 16]) -> usize {
    use core::sync::atomic::{AtomicU32, Ordering};
    static LO: AtomicU32 = AtomicU32::new(0);
    static HI: AtomicU32 = AtomicU32::new(0);
    let mut seed = ((HI.load(Ordering::Relaxed) as u64) << 32) | LO.load(Ordering::Relaxed) as u64;
    if seed == 0 {
        let mut h: u64 = 0xCBF2_9CE4_8422_2325;
        for _ in 0..16 {
            let t = crate::timer::ticks() as u64;
            // A spin whose length depends on what the clock already
            // says, so successive samples are not the same number.
            for _ in 0..(t & 0x3FF) {
                core::hint::spin_loop();
            }
            h ^= t ^ ((crate::timer::ticks() as u64) << 32);
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
        // Never zero: zero is this cache's "not sampled yet".
        seed = h | 1;
        HI.store((seed >> 32) as u32, Ordering::Relaxed);
        LO.store(seed as u32, Ordering::Relaxed);
    }
    out[..8].copy_from_slice(&seed.to_le_bytes());
    8
}
