//! A flash filesystem in littlefs's version 2 on-disk format, over any
//! [`Flash`]: erase blocks, byte-granular programming, no allocation,
//! host-testable against the reference implementation in both
//! directions.
//!
//! The format in one paragraph: every directory is a log kept in a
//! pair of erase blocks, appended commit by commit and rewritten into
//! the sibling block when full, each commit sealed by a CRC so a power
//! cut leaves the previous state intact; files live either inline in
//! that log or in a backwards-linked skip list of data blocks; free
//! space is not recorded anywhere, a mount walks the tree and derives
//! it. That is why NOR wants it: nothing is ever overwritten in place,
//! writes spread across the chip, and a torn write is not a lost
//! filesystem.
//!
//! RAM: a mounted volume owns a [`Buffers`] the caller declares as a
//! `static` (the used-block map and a one-block read cache, 5 KiB);
//! the volume itself is a few words, so it can live in a mount table
//! without a large value ever crossing a task stack.
//!
//! Verified two ways: host tests judge every image against the
//! reference implementation (littlefs-python) in both directions, and
//! the XMC4700's NOR ran format, copies, checksums, a reset with
//! remount, and a few hundred small writes and removals.
//!
//! Deviations from the reference, by design of the first version and
//! named here so a reader knows what to expect: rename is two commits
//! (create, then delete) rather than one atomic move through the
//! global state; no orphan bookkeeping, so a power cut inside mkdir can
//! leak a directory's blocks until a format; user attributes on
//! entries are not preserved across compaction. Superblocks are
//! written as version 2.0; version 2.1 volumes (forward CRCs) read fine.

#![cfg_attr(not(test), no_std)]

use core::cell::UnsafeCell;

mod read;
pub mod mkfs;
mod write;
#[cfg(test)]
mod tests;

pub use thyra_fs_core::{Entry, FsError, NAME_MAX};
pub use write::FileWriter;

use thyra_hal::Flash;

/// Blocks a volume may have: one bit each in the in-RAM used map.
pub const MAX_BLOCKS: u32 = 8192;
pub(crate) const BLOCK_NULL: u32 = 0xffff_ffff;

/// A metadata pair as fetched: which block is current, its revision,
/// where its log ends, the tag that ends it, how many ids it holds,
/// and where the directory list goes next.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mdir {
    pub pair: [u32; 2],
    pub rev: u32,
    /// End of the last valid commit in `pair[0]`.
    pub off: u32,
    /// The last tag of that commit, for walking the log backwards.
    pub etag: u32,
    pub count: u32,
    pub tail: [u32; 2],
    /// The tail is a hard tail: the same directory continues there.
    pub split: bool,
}

/// The RAM a volume needs beyond a few words: the used-block map and
/// the read cache, 5 KiB together. A `static` the caller owns, never a
/// value: a buffer this size materializing on a task stack on its way
/// into a mount table is a fault on the small boards. One `Volume`
/// per `Buffers`, reached through one lock (the mount table's).
pub struct Buffers {
    pub(crate) used: UnsafeCell<[u8; (MAX_BLOCKS / 8) as usize]>,
    pub(crate) cache: UnsafeCell<[u8; CACHE]>,
}

// SAFETY: only the one `Volume` built over a `Buffers` touches it, and
// that volume lives behind a single lock, so no two paths race here.
unsafe impl Sync for Buffers {}

impl Buffers {
    pub const fn new() -> Self {
        Self { used: UnsafeCell::new([0; (MAX_BLOCKS / 8) as usize]), cache: UnsafeCell::new([0; CACHE]) }
    }
}

impl Default for Buffers {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Volume<F: Flash> {
    pub(crate) dev: F,
    pub(crate) block_size: u32,
    pub(crate) block_count: u32,
    pub(crate) name_max: u32,
    pub(crate) bufs: &'static Buffers,
    /// Where the next allocation starts looking: rotates, so writes
    /// spread over the chip instead of hammering its low blocks.
    pub(crate) cursor: u32,
    /// Which window of which block the read cache holds; `BLOCK_NULL`
    /// when nothing. Log walks read a tag at a time, and a serial NOR
    /// charges a whole transaction per read, so the window turns a
    /// listing from thousands of bus transactions into one. Any
    /// program or erase of its block invalidates it.
    pub(crate) cache_block: u32,
    pub(crate) cache_off: u32,
}

/// Read cache window: a whole 4 KiB erase block on the NOR parts we
/// carry, a window of a larger block elsewhere.
pub(crate) const CACHE: usize = 4096;

/// Tag helpers. A tag is 32 bits: bit 31 clear when valid, an 11-bit
/// type (3 bits of class, 8 of chunk), a 10-bit id, a 10-bit length.
pub(crate) mod tag {
    pub const fn mk(t: u32, id: u32, len: u32) -> u32 {
        (t << 20) | (id << 10) | len
    }
    pub fn valid(t: u32) -> bool {
        t & (1 << 31) == 0
    }
    pub fn typ(t: u32) -> u32 {
        (t >> 20) & 0x7ff
    }
    pub fn type1(t: u32) -> u32 {
        (t >> 20) & 0x700
    }
    pub fn chunk(t: u32) -> u32 {
        (t >> 20) & 0xff
    }
    pub fn id(t: u32) -> u32 {
        (t >> 10) & 0x3ff
    }
    pub fn size(t: u32) -> u32 {
        t & 0x3ff
    }
    pub fn is_delete(t: u32) -> bool {
        size(t) == 0x3ff
    }
    /// Bytes a tag occupies in the log: itself and its data (a delete
    /// carries none).
    pub fn dsize(t: u32) -> u32 {
        4 + if is_delete(t) { 0 } else { size(t) }
    }
    /// The signed id shift a splice tag carries.
    pub fn splice(t: u32) -> i32 {
        chunk(t) as i8 as i32
    }

    pub const NAME: u32 = 0x000;
    pub const REG: u32 = 0x001;
    pub const DIR: u32 = 0x002;
    pub const SUPERBLOCK: u32 = 0x0ff;
    pub const STRUCT: u32 = 0x200;
    pub const DIRSTRUCT: u32 = 0x200;
    pub const INLINESTRUCT: u32 = 0x201;
    pub const CTZSTRUCT: u32 = 0x202;
    pub const SPLICE: u32 = 0x400;
    pub const CREATE: u32 = 0x401;
    pub const DELETE: u32 = 0x4ff;
    pub const CRC: u32 = 0x500;
    pub const TAIL: u32 = 0x600;
    pub const SOFTTAIL: u32 = 0x600;
    pub const HARDTAIL: u32 = 0x601;
}

/// The CRC the format uses everywhere: reflected 0x04c11db7, running
/// register kept as is (no final inversion).
pub(crate) fn crc32(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    crc
}

pub(crate) fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Revision comparison that survives wrap.
pub(crate) fn newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

impl<F: Flash> Volume<F> {
    pub fn into_device(self) -> F {
        self.dev
    }

    pub fn block_size(&self) -> u32 {
        self.block_size
    }

    pub fn block_count(&self) -> u32 {
        self.block_count
    }

    /// One bit per block, set while the block is referenced. Built by
    /// walking the whole tree at mount, kept current by every
    /// allocation and free; the format keeps no such map on disk.
    pub(crate) fn used(&self) -> &mut [u8; (MAX_BLOCKS / 8) as usize] {
        // SAFETY: see `Buffers`; `&mut self` methods are the only
        // writers and the volume is the buffers' one user.
        unsafe { &mut *self.bufs.used.get() }
    }

    pub(crate) fn cache(&self) -> &mut [u8; CACHE] {
        // SAFETY: as for `used`.
        unsafe { &mut *self.bufs.cache.get() }
    }

    pub(crate) fn is_used(&self, block: u32) -> bool {
        self.used()[(block / 8) as usize] & (1 << (block % 8)) != 0
    }

    pub(crate) fn mark(&mut self, block: u32, used: bool) {
        if block >= self.block_count {
            return;
        }
        if used {
            self.used()[(block / 8) as usize] |= 1 << (block % 8);
        } else {
            self.used()[(block / 8) as usize] &= !(1 << (block % 8));
        }
    }

    /// Blocks not referenced by anything.
    pub fn free_blocks(&self) -> u32 {
        (0..self.block_count).filter(|b| !self.is_used(*b)).count() as u32
    }
}
