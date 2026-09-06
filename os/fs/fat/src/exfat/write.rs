//! exFAT writes: files streamed in, delete, rename, mkdir and rmdir,
//! over the same no-allocation discipline as the reader.
//!
//! Crash honesty as for FAT: a new file's entry set is published with
//! no cluster and length 0 before any data moves, and patched with the
//! real first cluster and length only in [`FileWriter::finish`]; a
//! power cut mid-write leaves an empty file and clusters marked used
//! in the bitmap, never a length the reader would walk into garbage.
//!
//! What the format asks of a writer beyond FAT: every set carries a
//! checksum over its bytes, every name a hash of its up-cased form,
//! and free space lives in the bitmap (the FAT is only consulted for
//! chained extents). Files written here are always chained. A
//! directory that outgrows a contiguous extent is converted to a chain
//! and its length in the parent updated.

use thyra_hal::BlockDevice;

use super::read::{DirRef, Located, Pos};
use super::{
    Extent, Volume, ATTR_DIR, ENTRY_FILE, ENTRY_NAME, ENTRY_STREAM, FLAG_NOFAT, NAME_UNITS,
};
use crate::FsError;

/// The fixed timestamp every entry gets (2026-01-01 00:00:00): the
/// boards mostly have no clock, and a fixed date beats a wrong one.
const STAMP: u32 = ((46u32 << 9) | (1 << 5) | 1) << 16;
const FLAG_ALLOC_POSSIBLE: u8 = 0x01;
const ATTR_ARCHIVE: u16 = 0x20;
const EOC: u32 = 0xFFFF_FFFF;

/// The rotate-and-add checksum the format uses for entry sets (16-bit)
/// and name hashes.
fn sum16(sum: u16, byte: u8) -> u16 {
    ((sum & 1) << 15 | sum >> 1).wrapping_add(byte as u16)
}

impl<D: BlockDevice> Volume<D> {
    // ---- the bitmap ------------------------------------------------------

    /// Absolute LBA of byte `off` of `ext`.
    fn extent_sector(&mut self, ext: Extent, off: u64) -> Result<u32, FsError> {
        let per = self.cluster_bytes() as u64;
        let mut idx = off / per;
        let within = ((off % per) / 512) as u32;
        if ext.nofat {
            return Ok(self.cluster_lba(ext.first + idx as u32)? + within);
        }
        let mut c = ext.first;
        while idx > 0 {
            c = self.fat_next(c)?.ok_or(FsError::Corrupt)?;
            idx -= 1;
        }
        Ok(self.cluster_lba(c)? + within)
    }

    fn bit_set(&mut self, cluster: u32, used: bool) -> Result<(), FsError> {
        let bit = (cluster - 2) as u64;
        let lba = self.extent_sector(self.bitmap, bit / 8)?;
        let mut s = [0u8; 512];
        self.dev.read_block(lba, &mut s)?;
        let byte = ((bit / 8) % 512) as usize;
        let mask = 1u8 << (bit % 8);
        let now = s[byte] & mask != 0;
        if now == used {
            return Ok(());
        }
        if used {
            s[byte] |= mask;
        } else {
            s[byte] &= !mask;
        }
        self.dev.write_block(lba, &s)?;
        if let Some(f) = &mut self.free_hint {
            *f = if used {
                f.saturating_sub(1)
            } else {
                (*f + 1).min(self.cluster_count)
            };
        }
        Ok(())
    }

    fn fat_set(&mut self, cluster: u32, value: u32) -> Result<(), FsError> {
        let byte = cluster as u64 * 4;
        let lba = self.fat_start + (byte / 512) as u32;
        let mut s = [0u8; 512];
        self.dev.read_block(lba, &mut s)?;
        let off = (byte % 512) as usize;
        s[off..off + 4].copy_from_slice(&value.to_le_bytes());
        self.dev.write_block(lba, &s)?;
        Ok(())
    }

    /// One free cluster, marked used in the bitmap and, when `chain`
    /// names a predecessor, linked after it in the FAT (the new cluster
    /// is always end of chain). Zeroed when asked (directories).
    fn alloc_cluster(&mut self, chain: Option<u32>, zero: bool) -> Result<u32, FsError> {
        // Scan the bitmap a sector at a time from the start; the
        // volumes here are small enough that a hint buys little.
        let ext = self.bitmap;
        let total = self.cluster_count as u64;
        let mut s = [0u8; 512];
        let mut byte_off = 0u64;
        while byte_off * 8 < total {
            let lba = self.extent_sector(ext, byte_off)?;
            self.dev.read_block(lba, &mut s)?;
            for (i, b) in s.iter().enumerate() {
                let base_bit = (byte_off + i as u64) * 8;
                if base_bit >= total {
                    break;
                }
                if *b == 0xFF {
                    continue;
                }
                let free = (!*b).trailing_zeros() as u64;
                if base_bit + free >= total {
                    break;
                }
                let c = (base_bit + free) as u32 + 2;
                self.bit_set(c, true)?;
                self.fat_set(c, EOC)?;
                if let Some(p) = chain {
                    self.fat_set(p, c)?;
                }
                if zero {
                    let z = [0u8; 512];
                    let base = self.cluster_lba(c)?;
                    for k in 0..(1u32 << self.spc_shift) {
                        self.dev.write_block(base + k, &z)?;
                    }
                }
                return Ok(c);
            }
            byte_off += 512;
        }
        Err(FsError::Full)
    }

    /// Return every cluster of `ext` to the bitmap.
    fn free_extent(&mut self, ext: Extent) -> Result<(), FsError> {
        if ext.first < 2 || ext.len == 0 {
            return Ok(());
        }
        let mut c = ext.first;
        let mut idx = 0u64;
        for _ in 0..=self.cluster_count {
            if c < 2 || c - 2 >= self.cluster_count {
                return Ok(());
            }
            let next = self.next_in(&ext, c, idx).unwrap_or(None);
            self.bit_set(c, false)?;
            match next {
                Some(n) => {
                    c = n;
                    idx += 1;
                }
                None => return Ok(()),
            }
        }
        Ok(())
    }

    // ---- directory slots --------------------------------------------------

    fn read_slot(&mut self, p: Pos) -> Result<[u8; 32], FsError> {
        let lba = self.cluster_lba(p.cluster)? + p.sector;
        let mut s = [0u8; 512];
        self.dev.read_block(lba, &mut s)?;
        let mut e = [0u8; 32];
        e.copy_from_slice(&s[p.index * 32..p.index * 32 + 32]);
        Ok(e)
    }

    fn write_slot(&mut self, p: Pos, e: &[u8; 32]) -> Result<(), FsError> {
        let lba = self.cluster_lba(p.cluster)? + p.sector;
        let mut s = [0u8; 512];
        self.dev.read_block(lba, &mut s)?;
        s[p.index * 32..p.index * 32 + 32].copy_from_slice(e);
        self.dev.write_block(lba, &s)?;
        Ok(())
    }

    /// The slot after `p` in `dir`, growing the directory by a cluster
    /// when `p` was its last slot and `grow` allows it.
    fn next_slot(&mut self, dir: &mut DirRef, p: Pos, grow: bool) -> Result<Option<Pos>, FsError> {
        if p.index + 1 < 16 {
            return Ok(Some(Pos {
                index: p.index + 1,
                ..p
            }));
        }
        if p.sector + 1 < (1u32 << self.spc_shift) {
            return Ok(Some(Pos {
                cluster: p.cluster,
                sector: p.sector + 1,
                index: 0,
            }));
        }
        // Past this cluster: which is `p.cluster`'s index in the extent?
        let per = self.cluster_bytes() as u64;
        let idx = if dir.ext.nofat {
            (p.cluster - dir.ext.first) as u64
        } else {
            self.chain_index(dir.ext, p.cluster)?
        };
        if let Some(n) = self.next_in(&dir.ext, p.cluster, idx)? {
            return Ok(Some(Pos {
                cluster: n,
                sector: 0,
                index: 0,
            }));
        }
        if !grow {
            return Ok(None);
        }
        // Grow. A contiguous directory becomes a chain first, unless
        // the very next cluster happens to be the one we get.
        let new = self.alloc_cluster(None, true)?;
        let old_len = if dir.ext.nofat {
            dir.ext.len
        } else {
            (idx + 1) * per
        };
        if dir.ext.nofat && new != p.cluster + 1 {
            for c in dir.ext.first..p.cluster {
                self.fat_set(c, c + 1)?;
            }
            self.fat_set(p.cluster, new)?;
            dir.ext.nofat = false;
        } else if dir.ext.nofat {
            // Still contiguous; the fresh EOC entry is harmless.
        } else {
            self.fat_set(p.cluster, new)?;
        }
        dir.ext.len = old_len + per;
        // The directory's own set records its length and flags.
        if let Some(set) = dir.set {
            self.patch_stream(set, |st| {
                st[1] = FLAG_ALLOC_POSSIBLE | if dir.ext.nofat { FLAG_NOFAT } else { 0 };
                st[8..16].copy_from_slice(&dir.ext.len.to_le_bytes());
                st[24..32].copy_from_slice(&dir.ext.len.to_le_bytes());
            })?;
        }
        Ok(Some(Pos {
            cluster: new,
            sector: 0,
            index: 0,
        }))
    }

    /// Index of `target` within a chained extent.
    fn chain_index(&mut self, ext: Extent, target: u32) -> Result<u64, FsError> {
        let mut c = ext.first;
        let mut i = 0u64;
        for _ in 0..=self.cluster_count {
            if c == target {
                return Ok(i);
            }
            c = self.fat_next(c)?.ok_or(FsError::Corrupt)?;
            i += 1;
        }
        Err(FsError::Corrupt)
    }

    /// Find room for `n` consecutive slots in `dir`: a run of unused
    /// slots, or the end of the directory (grown as needed). Returns
    /// the first slot; the directory is not written yet.
    fn find_slots(&mut self, dir: &mut DirRef, n: usize) -> Result<Pos, FsError> {
        let mut p = Pos {
            cluster: dir.ext.first,
            sector: 0,
            index: 0,
        };
        let mut run_start = p;
        let mut run = 0usize;
        loop {
            let e = self.read_slot(p)?;
            if e[0] == 0x00 {
                // End of directory: everything from here is free.
                if run == 0 {
                    run_start = p;
                }
                return Ok(run_start);
            }
            if e[0] & 0x80 == 0 {
                if run == 0 {
                    run_start = p;
                }
                run += 1;
                if run == n {
                    return Ok(run_start);
                }
            } else {
                run = 0;
            }
            p = match self.next_slot(dir, p, false)? {
                Some(next) => next,
                None => {
                    // Full to the last slot: grow, and the run (if any)
                    // continues into the new cluster.
                    let next = self.next_slot(dir, p, true)?.ok_or(FsError::Full)?;
                    if run == 0 {
                        run_start = next;
                    }
                    return Ok(run_start);
                }
            };
        }
    }

    /// Rewrite the whole set starting at `first`: `entries` in order,
    /// checksum computed here. Slots beyond the set's end are left as
    /// they were, except that a set written at the end of a directory
    /// gets a 0x00 terminator after it when the slot exists.
    fn write_set(
        &mut self,
        dir: &mut DirRef,
        first: Pos,
        entries: &[[u8; 32]],
        terminate: bool,
    ) -> Result<(), FsError> {
        let mut sum = 0u16;
        for (i, e) in entries.iter().enumerate() {
            for (k, b) in e.iter().enumerate() {
                if i == 0 && (k == 2 || k == 3) {
                    continue;
                }
                sum = sum16(sum, *b);
            }
        }
        let mut p = first;
        for (i, e) in entries.iter().enumerate() {
            let mut e = *e;
            if i == 0 {
                e[2..4].copy_from_slice(&sum.to_le_bytes());
            }
            self.write_slot(p, &e)?;
            if i + 1 < entries.len() {
                p = self.next_slot(dir, p, true)?.ok_or(FsError::Full)?;
            }
        }
        if terminate {
            if let Some(after) = self.next_slot(dir, p, false)? {
                let e = self.read_slot(after)?;
                if e[0] != 0x00 {
                    // Only when we appended at the end: an existing
                    // in-use or deleted slot means we filled a gap.
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// Recompute and store a set's checksum after one of its entries
    /// changed in place.
    fn rechecksum(&mut self, set: Pos) -> Result<(), FsError> {
        let file = self.read_slot(set)?;
        let count = file[1] as usize;
        let mut sum = 0u16;
        let mut p = set;
        let mut dir = DirRef {
            ext: Extent {
                first: set.cluster,
                len: u64::MAX,
                nofat: false,
            },
            set: None,
        };
        for i in 0..=count {
            let e = self.read_slot(p)?;
            for (k, b) in e.iter().enumerate() {
                if i == 0 && (k == 2 || k == 3) {
                    continue;
                }
                sum = sum16(sum, *b);
            }
            if i < count {
                p = self
                    .next_slot(&mut dir, p, false)?
                    .ok_or(FsError::Corrupt)?;
            }
        }
        let mut file = file;
        file[2..4].copy_from_slice(&sum.to_le_bytes());
        self.write_slot(set, &file)
    }

    /// Edit the stream entry of the set at `set` (always the second
    /// entry) and refresh the checksum.
    fn patch_stream(&mut self, set: Pos, f: impl FnOnce(&mut [u8; 32])) -> Result<(), FsError> {
        let mut dir = DirRef {
            ext: Extent {
                first: set.cluster,
                len: u64::MAX,
                nofat: false,
            },
            set: None,
        };
        let sp = self
            .next_slot(&mut dir, set, false)?
            .ok_or(FsError::Corrupt)?;
        let mut st = self.read_slot(sp)?;
        f(&mut st);
        self.write_slot(sp, &st)?;
        self.rechecksum(set)
    }

    /// Mark every entry of the set at `set` unused.
    fn erase_set(&mut self, set: Pos, secondaries: u8) -> Result<(), FsError> {
        let mut dir = DirRef {
            ext: Extent {
                first: set.cluster,
                len: u64::MAX,
                nofat: false,
            },
            set: None,
        };
        let mut p = set;
        for i in 0..=secondaries as usize {
            let mut e = self.read_slot(p)?;
            e[0] &= 0x7F;
            self.write_slot(p, &e)?;
            if i < secondaries as usize {
                p = self
                    .next_slot(&mut dir, p, false)?
                    .ok_or(FsError::Corrupt)?;
            }
        }
        Ok(())
    }

    /// Build a set for `name` with the given attributes and extent and
    /// write it into `dir`. Returns the file entry's position.
    fn add_set(
        &mut self,
        dir: &mut DirRef,
        name: &str,
        attrs: u16,
        ext: Extent,
    ) -> Result<Pos, FsError> {
        let mut units = [0u16; NAME_UNITS];
        let n =
            super::str_to_units(name, &mut units).ok_or(FsError::Unsupported("name too long"))?;
        if n == 0 {
            return Err(FsError::NotFound);
        }
        let mut up = units;
        self.upcase_units(&mut up[..n])?;
        let mut hash = 0u16;
        for u in &up[..n] {
            for b in u.to_le_bytes() {
                hash = sum16(hash, b);
            }
        }
        let name_entries = n.div_ceil(15);
        let count = 1 + name_entries;
        let mut entries = [[0u8; 32]; 2 + 17];
        // File entry.
        let f = &mut entries[0];
        f[0] = ENTRY_FILE;
        f[1] = count as u8;
        f[4..6].copy_from_slice(&attrs.to_le_bytes());
        for off in [8usize, 12, 16] {
            f[off..off + 4].copy_from_slice(&STAMP.to_le_bytes());
        }
        // Stream entry.
        let s = &mut entries[1];
        s[0] = ENTRY_STREAM;
        s[1] = FLAG_ALLOC_POSSIBLE
            | if ext.nofat && ext.first >= 2 {
                FLAG_NOFAT
            } else {
                0
            };
        s[3] = n as u8;
        s[4..6].copy_from_slice(&hash.to_le_bytes());
        s[8..16].copy_from_slice(&ext.len.to_le_bytes());
        s[20..24].copy_from_slice(&ext.first.to_le_bytes());
        s[24..32].copy_from_slice(&ext.len.to_le_bytes());
        // Name entries.
        for i in 0..name_entries {
            let e = &mut entries[2 + i];
            e[0] = ENTRY_NAME;
            for k in 0..15 {
                let idx = i * 15 + k;
                if idx < n {
                    e[2 + 2 * k..4 + 2 * k].copy_from_slice(&units[idx].to_le_bytes());
                }
            }
        }
        let total = 2 + name_entries;
        let first = self.find_slots(dir, total)?;
        self.write_set(dir, first, &entries[..total], true)?;
        Ok(first)
    }

    // ---- the public operations ------------------------------------------------

    /// Start a new file at `path`; an existing file there is replaced.
    pub fn create(&mut self, path: &str) -> Result<FileWriter, FsError> {
        let (mut dir, base) = self.resolve_parent(path)?;
        if let Some(old) = self.find_in(dir, base)? {
            if old.attrs & ATTR_DIR != 0 {
                return Err(FsError::IsADirectory);
            }
            self.erase_set(old.at, old.secondaries)?;
            self.free_extent(old.extent)?;
        }
        let empty = Extent {
            first: 0,
            len: 0,
            nofat: false,
        };
        let at = self.add_set(&mut dir, base, ATTR_ARCHIVE, empty)?;
        Ok(FileWriter {
            at,
            first: 0,
            cur: 0,
            sector_in_cluster: 0,
            written: 0,
            buf: [0; 512],
            buf_len: 0,
        })
    }

    pub fn remove(&mut self, path: &str) -> Result<(), FsError> {
        let (dir, base) = self.resolve_parent(path)?;
        let f = self.find_in(dir, base)?.ok_or(FsError::NotFound)?;
        if f.attrs & ATTR_DIR != 0 {
            return Err(FsError::IsADirectory);
        }
        self.erase_set(f.at, f.secondaries)?;
        self.free_extent(f.extent)
    }

    pub fn mkdir(&mut self, path: &str) -> Result<(), FsError> {
        let (mut dir, base) = self.resolve_parent(path)?;
        if self.find_in(dir, base)?.is_some() {
            return Err(FsError::Unsupported("already exists"));
        }
        let c = self.alloc_cluster(None, true)?;
        // A one-cluster directory is contiguous by definition; exFAT
        // directories carry no "." or ".." entries.
        let ext = Extent {
            first: c,
            len: self.cluster_bytes() as u64,
            nofat: true,
        };
        self.add_set(&mut dir, base, ATTR_DIR, ext)?;
        Ok(())
    }

    pub fn rmdir(&mut self, path: &str) -> Result<(), FsError> {
        let (dir, base) = self.resolve_parent(path)?;
        let f = self.find_in(dir, base)?.ok_or(FsError::NotFound)?;
        if f.attrs & ATTR_DIR == 0 {
            return Err(FsError::NotADirectory);
        }
        let mut occupied = false;
        self.walk_dir(f.extent, None, |_, _, _| {
            occupied = true;
            Ok(false)
        })?;
        if occupied {
            return Err(FsError::NotEmpty);
        }
        self.erase_set(f.at, f.secondaries)?;
        self.free_extent(f.extent)
    }

    /// Rename or move a file within this volume: a new set pointing at
    /// the same extent, then the old set erased. `to` naming an
    /// existing directory moves the file into it under its old name;
    /// an existing file at the destination is replaced.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        let (fdir, fbase) = self.resolve_parent(from)?;
        let src = self.find_in(fdir, fbase)?.ok_or(FsError::NotFound)?;
        if src.attrs & ATTR_DIR != 0 {
            return Err(FsError::IsADirectory);
        }
        let (mut ddir, dbase) = match self.resolve(to) {
            Ok(Located::Dir(d)) => (d, fbase),
            _ => self.resolve_parent(to)?,
        };
        if let Some(dst) = self.find_in(ddir, dbase)? {
            if dst.at == src.at {
                return Ok(()); // mv onto itself
            }
            if dst.attrs & ATTR_DIR != 0 {
                return Err(FsError::IsADirectory);
            }
            self.erase_set(dst.at, dst.secondaries)?;
            self.free_extent(dst.extent)?;
        }
        self.add_set(&mut ddir, dbase, ATTR_ARCHIVE, src.extent)?;
        // The source set may have moved if the destination directory
        // is the same one and grew; look it up again before erasing.
        let src = self.find_in(fdir, fbase)?.ok_or(FsError::Corrupt)?;
        self.erase_set(src.at, src.secondaries)
    }

    /// Copy a file within this volume.
    pub fn copy(&mut self, from: &str, to: &str) -> Result<u32, FsError> {
        let ext = match self.resolve(from)? {
            Located::Dir(_) => return Err(FsError::IsADirectory),
            Located::File(e) => e,
        };
        let mut w = self.create(to)?;
        let mut remaining = ext.len;
        let mut c = ext.first;
        let mut idx = 0u64;
        let mut s = [0u8; 512];
        while remaining > 0 {
            let base = self.cluster_lba(c)?;
            for sec in 0..(1u32 << self.spc_shift) {
                if remaining == 0 {
                    break;
                }
                self.dev.read_block(base + sec, &mut s)?;
                let take = remaining.min(512) as usize;
                w.write(self, &s[..take])?;
                remaining -= take as u64;
            }
            if remaining > 0 {
                c = self.next_in(&ext, c, idx)?.ok_or(FsError::Corrupt)?;
                idx += 1;
            }
        }
        w.finish(self)
    }
}

/// A file being written: clusters are allocated as data arrives and
/// the set is patched in [`FileWriter::finish`].
pub struct FileWriter {
    at: Pos,
    first: u32,
    cur: u32,
    sector_in_cluster: u32,
    written: u64,
    buf: [u8; 512],
    buf_len: usize,
}

impl FileWriter {
    pub fn write<D: BlockDevice>(
        &mut self,
        vol: &mut Volume<D>,
        mut data: &[u8],
    ) -> Result<(), FsError> {
        while !data.is_empty() {
            let take = data.len().min(512 - self.buf_len);
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 512 {
                self.flush(vol)?;
            }
        }
        Ok(())
    }

    fn flush<D: BlockDevice>(&mut self, vol: &mut Volume<D>) -> Result<(), FsError> {
        if self.buf_len == 0 {
            return Ok(());
        }
        let per_cluster = 1u32 << vol.spc_shift;
        if self.first == 0 {
            let c = vol.alloc_cluster(None, false)?;
            self.first = c;
            self.cur = c;
            self.sector_in_cluster = 0;
        } else if self.sector_in_cluster == per_cluster {
            let c = vol.alloc_cluster(Some(self.cur), false)?;
            self.cur = c;
            self.sector_in_cluster = 0;
        }
        let lba = vol.cluster_lba(self.cur)? + self.sector_in_cluster;
        vol.dev.write_block(lba, &self.buf)?;
        self.sector_in_cluster += 1;
        self.written += self.buf_len as u64;
        self.buf = [0; 512];
        self.buf_len = 0;
        Ok(())
    }

    /// Flush the tail and publish the extent; returns the byte count
    /// (saturated at 4 GiB).
    pub fn finish<D: BlockDevice>(mut self, vol: &mut Volume<D>) -> Result<u32, FsError> {
        self.flush(vol)?;
        let (first, len) = (self.first, self.written);
        vol.patch_stream(self.at, |st| {
            st[1] = FLAG_ALLOC_POSSIBLE; // chained
            st[8..16].copy_from_slice(&len.to_le_bytes());
            st[20..24].copy_from_slice(&first.to_le_bytes());
            st[24..32].copy_from_slice(&len.to_le_bytes());
        })?;
        Ok(len.min(u32::MAX as u64) as u32)
    }
}
