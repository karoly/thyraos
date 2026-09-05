//! Write support: create/stream files, delete, rename, mkdir/rmdir,
//! and free-space accounting, over the same no-allocation discipline
//! as the reader. Every FAT update lands in every FAT copy; directory
//! entries are edited read-modify-write a sector at a time.
//!
//! Crash honesty: a file is created (or truncated) with size 0 and no
//! chain BEFORE data flows, and its directory entry is patched with
//! the real first cluster and size only in [`FileWriter::finish`]. A
//! power cut mid-write therefore leaves an empty file plus orphaned
//! (leaked) clusters, never a chain the reader could walk into
//! garbage. `fsck` is out of scope; leaks are reclaimed by the next
//! mkfs.

use thyra_hal::BlockDevice;

use crate::{checksum, u16le, Dir, FatKind, FsError, Located, Volume, NAME_MAX};

/// Longest supported name: [`NAME_MAX`] bytes = 5 LFN pieces.
const MAX_LFN_SLOTS: usize = NAME_MAX.div_ceil(13);
/// An entry group: the 8.3 slot plus its long-name pieces.
const MAX_GROUP: usize = MAX_LFN_SLOTS + 1;

/// 2026-08-04, the crate's fixed timestamp (no RTC is plumbed here);
/// mkfs uses the same one.
pub(crate) const DATE: u16 = ((2026 - 1980) << 9) | (8 << 5) | 4;

/// A directory slot's location on disk.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Slot {
    lba: u32,
    off: u16,
}

/// A located directory entry: the 8.3 slot, the long-name slots
/// preceding it, and the facts needed to act on it.
struct Found {
    slot: Slot,
    group: [Slot; MAX_GROUP],
    group_len: usize,
    cluster: u32,
    size: u32,
    is_dir: bool,
}

/// Walks a directory's sectors in order, remembering the last chain
/// cluster so a full directory can be extended.
struct DirSectors {
    dir: Dir,
    sector: u32,
    last_cluster: u32,
    /// Chain hops so far: bounded by the volume's cluster count, so a
    /// corrupt FAT with a looped directory chain errors instead of
    /// spinning forever (the same guard free_chain carries).
    hops: u32,
}

impl DirSectors {
    fn new(dir: Dir) -> DirSectors {
        let last = match dir {
            Dir::Chain(c) => c,
            Dir::Linear { .. } => 0,
        };
        DirSectors { dir, sector: 0, last_cluster: last, hops: 0 }
    }

    fn next<D: BlockDevice>(&mut self, vol: &mut Volume<D>) -> Result<Option<u32>, FsError> {
        match self.dir {
            Dir::Linear { start, sectors } => {
                if self.sector >= sectors {
                    return Ok(None);
                }
                self.sector += 1;
                Ok(Some(start + self.sector - 1))
            }
            Dir::Chain(c) => {
                if c < 2 || c - 2 >= vol.total_clusters {
                    return Err(FsError::Corrupt);
                }
                if self.sector >= vol.sectors_per_cluster {
                    self.hops += 1;
                    if self.hops > vol.total_clusters {
                        return Err(FsError::Corrupt);
                    }
                    match vol.next_cluster(c)? {
                        Some(n) => {
                            self.dir = Dir::Chain(n);
                            self.last_cluster = n;
                            self.sector = 0;
                            return self.next(vol);
                        }
                        None => return Ok(None),
                    }
                }
                self.sector += 1;
                Ok(Some(vol.data_start + (c - 2) * vol.sectors_per_cluster + self.sector - 1))
            }
        }
    }
}

impl<D: BlockDevice> Volume<D> {
    // ---- FAT edits ---------------------------------------------------------

    /// Raw FAT entry (0 = free), without end-of-chain interpretation.
    fn fat_raw(&mut self, cluster: u32) -> Result<u32, FsError> {
        let mut s = [0u8; 512];
        match self.kind {
            FatKind::Fat16 => {
                let byte = cluster * 2;
                self.dev.read_block(self.fat_start + byte / 512, &mut s)?;
                Ok(u16le(&s, (byte % 512) as usize) as u32)
            }
            FatKind::Fat32 => {
                let byte = cluster * 4;
                self.dev.read_block(self.fat_start + byte / 512, &mut s)?;
                Ok(crate::u32le(&s, (byte % 512) as usize) & 0x0FFF_FFFF)
            }
        }
    }

    /// Write one FAT entry into every FAT copy.
    pub(crate) fn fat_set(&mut self, cluster: u32, value: u32) -> Result<(), FsError> {
        let mut s = [0u8; 512];
        let (byte, width) = match self.kind {
            FatKind::Fat16 => (cluster * 2, 2usize),
            FatKind::Fat32 => (cluster * 4, 4usize),
        };
        for copy in 0..self.num_fats {
            let lba = self.fat_start + copy * self.fat_size + byte / 512;
            let off = (byte % 512) as usize;
            self.dev.read_block(lba, &mut s)?;
            match width {
                2 => s[off..off + 2].copy_from_slice(&(value as u16).to_le_bytes()),
                _ => {
                    // Top nibble of a FAT32 entry is reserved: preserve.
                    let old = crate::u32le(&s, off) & 0xF000_0000;
                    s[off..off + 4].copy_from_slice(&(old | (value & 0x0FFF_FFFF)).to_le_bytes());
                }
            }
            self.dev.write_block(lba, &s)?;
        }
        Ok(())
    }

    fn eoc(&self) -> u32 {
        match self.kind {
            FatKind::Fat16 => 0xFFFF,
            FatKind::Fat32 => 0x0FFF_FFFF,
        }
    }

    /// Allocate one free cluster (optionally zero-filled, for
    /// directories), link it after `prev` when given, mark it end of
    /// chain. The rolling hint keeps sequential writes O(n).
    fn alloc_cluster(&mut self, prev: Option<u32>, zero: bool) -> Result<u32, FsError> {
        let first = 2u32;
        let end = 2 + self.total_clusters;
        let mut c = self.alloc_hint.clamp(first, end - 1);
        for _ in 0..self.total_clusters {
            if self.fat_raw(c)? == 0 {
                self.fat_set(c, self.eoc())?;
                if let Some(p) = prev {
                    self.fat_set(p, c)?;
                }
                if zero {
                    let z = [0u8; 512];
                    let base = self.data_start + (c - 2) * self.sectors_per_cluster;
                    for s in 0..self.sectors_per_cluster {
                        self.dev.write_block(base + s, &z)?;
                    }
                }
                self.alloc_hint = if c + 1 < end { c + 1 } else { first };
                if let Some(f) = &mut self.free_hint {
                    *f = f.saturating_sub(1);
                }
                return Ok(c);
            }
            c = if c + 1 < end { c + 1 } else { first };
        }
        Err(FsError::Full)
    }

    /// Write the free count and the next-free hint into FAT32's FSInfo
    /// sector, once per operation that changed them. Other operating
    /// systems show the count in their free-space reports and their
    /// checkers compare it against the FAT.
    pub(crate) fn fsinfo_sync(&mut self) -> Result<(), FsError> {
        let (Some(lba), Some(free)) = (self.fsinfo, self.free_hint) else {
            return Ok(());
        };
        let mut s = [0u8; 512];
        self.dev.read_block(lba, &mut s)?;
        s[488..492].copy_from_slice(&free.to_le_bytes());
        s[492..496].copy_from_slice(&self.alloc_hint.to_le_bytes());
        self.dev.write_block(lba, &s)?;
        Ok(())
    }

    /// Free a whole chain starting at `first`.
    fn free_chain(&mut self, first: u32) -> Result<(), FsError> {
        let mut c = first;
        // Bounded by the volume size so a corrupt loopy chain cannot
        // spin forever.
        for _ in 0..=self.total_clusters {
            if c < 2 || c - 2 >= self.total_clusters {
                return Ok(()); // chain left the volume: stop quietly
            }
            let next = self.next_cluster(c).unwrap_or(None);
            self.fat_set(c, 0)?;
            self.alloc_hint = self.alloc_hint.min(c);
            if let Some(f) = &mut self.free_hint {
                *f = (*f + 1).min(self.total_clusters);
            }
            match next {
                Some(n) => c = n,
                None => return Ok(()),
            }
        }
        Ok(())
    }

    // ---- directory entry plumbing ------------------------------------------

    /// Find `name` (long name or 8.3 alias, case-insensitive) in
    /// `dir`, with the slot positions needed to edit or erase it.
    fn find_named(&mut self, dir: Dir, name: &str) -> Result<Option<Found>, FsError> {
        let mut sectors = DirSectors::new(dir);
        let mut sector = [0u8; 512];
        let mut lfn = crate::LfnAssembler::new();
        let mut group = [Slot { lba: 0, off: 0 }; MAX_GROUP];
        let mut group_len = 0usize;
        while let Some(lba) = sectors.next(self)? {
            self.dev.read_block(lba, &mut sector)?;
            for (i, e) in sector.chunks_exact(32).enumerate() {
                let slot = Slot { lba, off: (i * 32) as u16 };
                match e[0] {
                    0x00 => return Ok(None),
                    0xE5 => {
                        lfn.reset();
                        group_len = 0;
                        continue;
                    }
                    _ => {}
                }
                let attr = e[11];
                if attr & 0x0F == 0x0F {
                    if e[0] & 0x40 != 0 {
                        group_len = 0; // a fresh group starts
                    }
                    if group_len < MAX_GROUP {
                        group[group_len] = slot;
                        group_len += 1;
                    }
                    lfn.take(e);
                    continue;
                }
                if attr & 0x08 != 0 {
                    lfn.reset();
                    group_len = 0;
                    continue;
                }
                let mut entry = crate::Entry {
                    name: [0; NAME_MAX],
                    name_len: 0,
                    alias: [0; 12],
                    alias_len: 0,
                    is_dir: attr & 0x10 != 0,
                    size: crate::u32le(e, 28),
                };
                if lfn.finish(e, &mut entry) {
                    let (mut buf, mut len) = ([0u8; 12], 0);
                    crate::format_short(e, &mut buf, &mut len);
                    entry.alias = buf;
                    entry.alias_len = len;
                } else {
                    let (mut buf, mut len) = ([0u8; 12], 0);
                    crate::format_short(e, &mut buf, &mut len);
                    entry.name[..len].copy_from_slice(&buf[..len]);
                    entry.name_len = len;
                    group_len = 0; // no long name belonged to this one
                }
                if entry.matches(name) {
                    let cluster = (u16le(e, 20) as u32) << 16 | u16le(e, 26) as u32;
                    let mut g = [Slot { lba: 0, off: 0 }; MAX_GROUP];
                    g[..group_len].copy_from_slice(&group[..group_len]);
                    return Ok(Some(Found {
                        slot,
                        group: g,
                        group_len,
                        cluster,
                        size: entry.size,
                        is_dir: entry.is_dir,
                    }));
                }
                group_len = 0;
            }
        }
        Ok(None)
    }

    /// Read-modify-write one 32-byte directory slot.
    fn write_slot(&mut self, slot: Slot, bytes: &[u8; 32]) -> Result<(), FsError> {
        let mut s = [0u8; 512];
        self.dev.read_block(slot.lba, &mut s)?;
        s[slot.off as usize..slot.off as usize + 32].copy_from_slice(bytes);
        self.dev.write_block(slot.lba, &s)?;
        Ok(())
    }

    /// Mark an entry's whole group (long-name pieces + 8.3) deleted.
    fn erase_entry(&mut self, found: &Found) -> Result<(), FsError> {
        let mut s = [0u8; 512];
        for slot in found.group[..found.group_len].iter().chain(core::iter::once(&found.slot)) {
            self.dev.read_block(slot.lba, &mut s)?;
            s[slot.off as usize] = 0xE5;
            self.dev.write_block(slot.lba, &s)?;
        }
        Ok(())
    }

    /// Patch an 8.3 slot's first cluster and size in place.
    fn patch_entry(&mut self, slot: Slot, cluster: u32, size: u32) -> Result<(), FsError> {
        let mut s = [0u8; 512];
        self.dev.read_block(slot.lba, &mut s)?;
        let o = slot.off as usize;
        s[o + 20..o + 22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
        s[o + 26..o + 28].copy_from_slice(&(cluster as u16).to_le_bytes());
        s[o + 28..o + 32].copy_from_slice(&size.to_le_bytes());
        self.dev.write_block(slot.lba, &s)?;
        Ok(())
    }

    /// Find `count` contiguous free slots in `dir`, extending a chain
    /// directory by one zeroed cluster when it runs out of room. The
    /// zeroed tail rule keeps the end-of-directory marker intact: new
    /// clusters (and the formatter's root) arrive all-zero, and
    /// deletion writes 0xE5, never 0x00.
    fn free_slots(&mut self, dir: Dir, count: usize) -> Result<[Slot; MAX_GROUP], FsError> {
        debug_assert!(count <= MAX_GROUP);
        let mut run = [Slot { lba: 0, off: 0 }; MAX_GROUP];
        let mut run_len = 0usize;
        let mut sectors = DirSectors::new(dir);
        let mut sector = [0u8; 512];
        while let Some(lba) = sectors.next(self)? {
            self.dev.read_block(lba, &mut sector)?;
            for (i, e) in sector.chunks_exact(32).enumerate() {
                if e[0] == 0x00 || e[0] == 0xE5 {
                    if run_len < MAX_GROUP {
                        run[run_len] = Slot { lba, off: (i * 32) as u16 };
                    }
                    run_len += 1;
                    if run_len >= count {
                        return Ok(run);
                    }
                } else {
                    run_len = 0;
                }
            }
        }
        // Out of room: linear roots are fixed, chains grow.
        match dir {
            Dir::Linear { .. } => Err(FsError::Full),
            Dir::Chain(_) => {
                let last = sectors.last_cluster;
                let c = self.alloc_cluster(Some(last), true)?;
                let base = self.data_start + (c - 2) * self.sectors_per_cluster;
                // The run may straddle the boundary: keep what the old
                // tail contributed and continue into the new cluster.
                let mut lba = base;
                let mut off = 0u16;
                while run_len < count {
                    run[run_len] = Slot { lba, off };
                    run_len += 1;
                    off += 32;
                    if off == 512 {
                        off = 0;
                        lba += 1;
                    }
                }
                Ok(run)
            }
        }
    }

    /// Whether `name` fits a plain 8.3 entry; returns the padded
    /// uppercase form when it does.
    fn short_name_of(name: &str) -> Option<[u8; 11]> {
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) => (s, e),
            None => (name, ""),
        };
        if stem.is_empty() || stem.len() > 8 || ext.len() > 3 {
            return None;
        }
        let ok = |s: &str| {
            s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'~' | b'$' | b'!' | b'#' | b'&' | b'@'))
        };
        if !ok(stem) || !ok(ext) {
            return None;
        }
        let mut out = [b' '; 11];
        for (i, b) in stem.bytes().enumerate() {
            out[i] = b.to_ascii_uppercase();
        }
        for (i, b) in ext.bytes().enumerate() {
            out[8 + i] = b.to_ascii_uppercase();
        }
        Some(out)
    }

    /// A unique NAME~N alias for a long name in `dir`.
    fn make_alias(&mut self, dir: Dir, name: &str) -> Result<[u8; 11], FsError> {
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) => (s, e),
            None => (name, ""),
        };
        let mut base = [b' '; 8];
        let mut n = 0;
        for b in stem.bytes() {
            if n == 6 {
                break;
            }
            if b.is_ascii_alphanumeric() {
                base[n] = b.to_ascii_uppercase();
                n += 1;
            }
        }
        if n == 0 {
            base[0] = b'X';
            n = 1;
        }
        let mut e3 = [b' '; 3];
        for (i, b) in ext.bytes().filter(|b| b.is_ascii_alphanumeric()).take(3).enumerate() {
            e3[i] = b.to_ascii_uppercase();
        }
        for tail in 1..100u32 {
            let mut cand = [b' '; 11];
            // Base truncated so BASE~NN always fits the 8-char stem.
            let keep = n.min(if tail >= 10 { 5 } else { 6 });
            cand[..keep].copy_from_slice(&base[..keep]);
            cand[keep] = b'~';
            if tail >= 10 {
                cand[keep + 1] = b'0' + (tail / 10) as u8;
                cand[keep + 2] = b'0' + (tail % 10) as u8;
            } else {
                cand[keep + 1] = b'0' + tail as u8;
            }
            cand[8..11].copy_from_slice(&e3);
            // Present the candidate the way `matches` sees aliases.
            let mut disp = [0u8; 12];
            let mut dlen = 0;
            crate::format_short(&{
                let mut raw = [0u8; 32];
                raw[..11].copy_from_slice(&cand);
                raw
            }, &mut disp, &mut dlen);
            let disp = core::str::from_utf8(&disp[..dlen]).unwrap_or("");
            if self.find_named(dir, disp)?.is_none() {
                return Ok(cand);
            }
        }
        Err(FsError::Full)
    }

    /// Write a new directory entry (with long-name pieces when the
    /// name needs them); returns the 8.3 slot for later patching.
    fn add_entry(
        &mut self,
        dir: Dir,
        name: &str,
        cluster: u32,
        size: u32,
        attr: u8,
    ) -> Result<Slot, FsError> {
        if name.is_empty() || name.len() > NAME_MAX || name.contains('/') {
            return Err(FsError::Unsupported("bad file name"));
        }
        let mut raw = [0u8; 32];
        let short = Self::short_name_of(name);
        let (slots_needed, short_bytes) = match short {
            Some(s) => (1, s),
            None => {
                let pieces = name.len().div_ceil(13);
                (pieces + 1, self.make_alias(dir, name)?)
            }
        };
        let run = self.free_slots(dir, slots_needed)?;
        // Long-name pieces first (highest ordinal leading), then 8.3.
        if short.is_none() {
            let pieces = slots_needed - 1;
            let sum = checksum(&short_bytes);
            for p in 0..pieces {
                let ord = (pieces - p) as u8;
                let mut l = [0u8; 32];
                l[0] = ord | if p == 0 { 0x40 } else { 0 };
                l[11] = 0x0F;
                l[13] = sum;
                const OFFS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
                let start = (ord as usize - 1) * 13;
                for (i, off) in OFFS.iter().enumerate() {
                    let unit: u16 = match name.as_bytes().get(start + i) {
                        Some(&b) => b as u16,
                        None if start + i == name.len() => 0x0000,
                        None => 0xFFFF,
                    };
                    l[*off..*off + 2].copy_from_slice(&unit.to_le_bytes());
                }
                self.write_slot(run[p], &l)?;
            }
        }
        raw[..11].copy_from_slice(&short_bytes);
        raw[11] = attr;
        raw[22..24].copy_from_slice(&0u16.to_le_bytes()); // time
        raw[24..26].copy_from_slice(&DATE.to_le_bytes());
        raw[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
        raw[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
        raw[28..32].copy_from_slice(&size.to_le_bytes());
        let slot = run[slots_needed - 1];
        self.write_slot(slot, &raw)?;
        Ok(slot)
    }

    /// Split a normalized path into (parent path, base name).
    fn split_path(path: &str) -> Result<(&str, &str), FsError> {
        let path = path.trim_end_matches('/');
        match path.rfind('/') {
            Some(i) => {
                let base = &path[i + 1..];
                if base.is_empty() {
                    Err(FsError::Unsupported("bad file name"))
                } else {
                    Ok((&path[..i], base))
                }
            }
            None if path.is_empty() => Err(FsError::Unsupported("bad file name")),
            None => Ok(("", path)),
        }
    }

    fn resolve_dir(&mut self, path: &str) -> Result<Dir, FsError> {
        match self.resolve(path)? {
            Located::Dir(d) => Ok(d),
            Located::File { .. } => Err(FsError::NotADirectory),
        }
    }

    // ---- the public write API ----------------------------------------------

    /// Create (or truncate) a file and return a streaming writer. The
    /// entry sits at size 0 with no chain until [`FileWriter::finish`]
    /// publishes the real values.
    pub fn create(&mut self, path: &str) -> Result<FileWriter, FsError> {
        let (parent, base) = Self::split_path(path)?;
        let dir = self.resolve_dir(parent)?;
        let slot = match self.find_named(dir, base)? {
            Some(found) => {
                if found.is_dir {
                    return Err(FsError::IsADirectory);
                }
                if found.cluster != 0 {
                    self.free_chain(found.cluster)?;
                }
                self.patch_entry(found.slot, 0, 0)?;
                found.slot
            }
            None => self.add_entry(dir, base, 0, 0, 0x20)?,
        };
        Ok(FileWriter {
            entry: slot,
            first: 0,
            cur: 0,
            sector_in_cluster: 0,
            written: 0,
            buf: [0; 512],
            buf_len: 0,
        })
    }

    /// Delete a file (not a directory; see [`Volume::rmdir`]).
    pub fn remove(&mut self, path: &str) -> Result<(), FsError> {
        let (parent, base) = Self::split_path(path)?;
        let dir = self.resolve_dir(parent)?;
        let found = self.find_named(dir, base)?.ok_or(FsError::NotFound)?;
        if found.is_dir {
            return Err(FsError::IsADirectory);
        }
        self.erase_entry(&found)?;
        if found.cluster != 0 {
            self.free_chain(found.cluster)?;
        }
        self.fsinfo_sync()
    }

    /// Rename or move a file within this volume: a new directory entry
    /// pointing at the same chain, then the old entry erased. `to`
    /// naming an existing directory moves the file into it under its
    /// old name; an existing file at the destination is replaced.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        let (fparent, fbase) = Self::split_path(from)?;
        let fdir = self.resolve_dir(fparent)?;
        let src = self.find_named(fdir, fbase)?.ok_or(FsError::NotFound)?;
        if src.is_dir {
            return Err(FsError::IsADirectory);
        }
        let (ddir, dbase_buf);
        match self.resolve(to) {
            Ok(Located::Dir(d)) => {
                ddir = d;
                dbase_buf = fbase;
            }
            _ => {
                let (dparent, dbase) = Self::split_path(to)?;
                ddir = self.resolve_dir(dparent)?;
                dbase_buf = dbase;
            }
        }
        if let Some(dst) = self.find_named(ddir, dbase_buf)? {
            if dst.slot == src.slot {
                return Ok(()); // mv onto itself
            }
            if dst.is_dir {
                return Err(FsError::IsADirectory);
            }
            self.erase_entry(&dst)?;
            if dst.cluster != 0 {
                self.free_chain(dst.cluster)?;
            }
        }
        self.add_entry(ddir, dbase_buf, src.cluster, src.size, 0x20)?;
        // Erase the old entry WITHOUT freeing the chain: it moved.
        self.erase_entry(&src)?;
        self.fsinfo_sync()
    }

    /// Create a directory (with its `.` and `..` entries).
    pub fn mkdir(&mut self, path: &str) -> Result<(), FsError> {
        let (parent, base) = Self::split_path(path)?;
        let dir = self.resolve_dir(parent)?;
        if self.find_named(dir, base)?.is_some() {
            return Err(FsError::Unsupported("already exists"));
        }
        let c = self.alloc_cluster(None, true)?;
        // ".." names the root as cluster 0 whatever the root is: the
        // FAT16 linear run, or FAT32's root chain (whose real first
        // cluster must NOT appear here; checkers flag it).
        let parent_cluster = match dir {
            Dir::Linear { .. } => 0,
            Dir::Chain(first) if matches!(self.root, Dir::Chain(r) if r == first) => 0,
            Dir::Chain(first) => first,
        };
        let mut s = [0u8; 512];
        let mut dot = [0u8; 32];
        dot[..11].copy_from_slice(b".          ");
        dot[11] = 0x10;
        dot[24..26].copy_from_slice(&DATE.to_le_bytes());
        dot[20..22].copy_from_slice(&((c >> 16) as u16).to_le_bytes());
        dot[26..28].copy_from_slice(&(c as u16).to_le_bytes());
        s[..32].copy_from_slice(&dot);
        dot[..11].copy_from_slice(b"..         ");
        dot[20..22].copy_from_slice(&((parent_cluster >> 16) as u16).to_le_bytes());
        dot[26..28].copy_from_slice(&(parent_cluster as u16).to_le_bytes());
        s[32..64].copy_from_slice(&dot);
        self.dev.write_block(self.data_start + (c - 2) * self.sectors_per_cluster, &s)?;
        self.add_entry(dir, base, c, 0, 0x10)?;
        self.fsinfo_sync()
    }

    /// Remove an empty directory.
    pub fn rmdir(&mut self, path: &str) -> Result<(), FsError> {
        let (parent, base) = Self::split_path(path)?;
        let dir = self.resolve_dir(parent)?;
        let found = self.find_named(dir, base)?.ok_or(FsError::NotFound)?;
        if !found.is_dir {
            return Err(FsError::NotADirectory);
        }
        let mut occupied = false;
        self.walk_dir(Dir::Chain(found.cluster), |e, _| {
            if e.name() != "." && e.name() != ".." {
                occupied = true;
                return Ok(false);
            }
            Ok(true)
        })?;
        if occupied {
            return Err(FsError::NotEmpty);
        }
        self.erase_entry(&found)?;
        self.free_chain(found.cluster)?;
        self.fsinfo_sync()
    }

    /// Copy a file within this volume (cross-volume copies are the
    /// caller's loop over two volumes).
    pub fn copy(&mut self, from: &str, to: &str) -> Result<u32, FsError> {
        let (mut cluster, size) = match self.resolve(from)? {
            Located::Dir(_) => return Err(FsError::IsADirectory),
            Located::File { cluster, size } => (cluster, size),
        };
        let mut w = self.create(to)?;
        let mut remaining = size as usize;
        let mut sector = [0u8; 512];
        while remaining > 0 {
            if cluster < 2 || cluster - 2 >= self.total_clusters {
                return Err(FsError::Corrupt);
            }
            let first = self.data_start + (cluster - 2) * self.sectors_per_cluster;
            for s in 0..self.sectors_per_cluster {
                if remaining == 0 {
                    break;
                }
                self.dev.read_block(first + s, &mut sector)?;
                let take = remaining.min(512);
                w.write(self, &sector[..take])?;
                remaining -= take;
            }
            if remaining > 0 {
                cluster = match self.next_cluster(cluster)? {
                    Some(c) => c,
                    None => return Err(FsError::Corrupt),
                };
            }
        }
        w.finish(self)
    }

    /// Create `path` holding exactly `data`; returns the byte count.
    pub fn write_all(&mut self, path: &str, data: &[u8]) -> Result<u32, FsError> {
        let mut w = self.create(path)?;
        w.write(self, data)?;
        w.finish(self)
    }

    /// Copy `from` on `src` into `to` on this volume, streaming sector
    /// by sector, so two volumes on two devices never need a buffer
    /// the size of the file between them.
    pub fn copy_from<S: BlockDevice>(
        &mut self,
        src: &mut Volume<S>,
        from: &str,
        to: &str,
    ) -> Result<u32, FsError> {
        let mut w = self.create(to)?;
        let mut werr = None;
        src.read_with(from, |chunk| match w.write(self, chunk) {
            Ok(()) => true,
            Err(e) => {
                werr = Some(e);
                false
            }
        })?;
        if let Some(e) = werr {
            return Err(e);
        }
        w.finish(self)
    }

    /// Data clusters in the volume (each [`Volume::cluster_bytes`]).
    pub fn total_data_clusters(&self) -> u32 {
        self.total_clusters
    }

    /// Free clusters: the maintained count when the volume has one
    /// (FAT32 with a valid FSInfo, or after one scan here), otherwise
    /// one sequential scan of the first FAT.
    pub fn free_clusters(&mut self) -> Result<u32, FsError> {
        if let Some(f) = self.free_hint {
            return Ok(f);
        }
        let free = self.count_free_clusters()?;
        // The first scan of an "unknown" volume repairs FSInfo, so the
        // next mount (here or elsewhere) does not scan again.
        self.free_hint = Some(free);
        self.fsinfo_sync()?;
        Ok(free)
    }

    /// Free clusters by walking the whole FAT, whatever FSInfo says.
    pub fn count_free_clusters(&mut self) -> Result<u32, FsError> {
        let mut s = [0u8; 512];
        let mut free = 0u32;
        let per = match self.kind {
            FatKind::Fat16 => 256u32,
            FatKind::Fat32 => 128u32,
        };
        let end = 2 + self.total_clusters;
        let mut c = 2u32;
        while c < end {
            // (c / per) indexes the FAT sector holding cluster c.
            let lba = self.fat_start + c / per;
            self.dev.read_block(lba, &mut s)?;
            let upto = ((c / per + 1) * per).min(end);
            while c < upto {
                let v = match self.kind {
                    FatKind::Fat16 => u16le(&s, (c % per * 2) as usize) as u32,
                    FatKind::Fat32 => crate::u32le(&s, (c % per * 4) as usize) & 0x0FFF_FFFF,
                };
                if v == 0 {
                    free += 1;
                }
                c += 1;
            }
        }
        Ok(free)
    }
}

/// A streaming file writer. Holds no borrow of the volume: every call
/// takes it, so copies within one volume and shell-level moves across
/// mounts stay borrow-checker-friendly. Buffered one sector at a time;
/// clusters are allocated as data arrives and the directory entry is
/// published in [`FileWriter::finish`].
pub struct FileWriter {
    entry: Slot,
    first: u32,
    cur: u32,
    sector_in_cluster: u32,
    written: u32,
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
        if self.first == 0 {
            let c = vol.alloc_cluster(None, false)?;
            self.first = c;
            self.cur = c;
            self.sector_in_cluster = 0;
        } else if self.sector_in_cluster == vol.sectors_per_cluster {
            let c = vol.alloc_cluster(Some(self.cur), false)?;
            self.cur = c;
            self.sector_in_cluster = 0;
        }
        let lba = vol.data_start + (self.cur - 2) * vol.sectors_per_cluster + self.sector_in_cluster;
        vol.dev.write_block(lba, &self.buf)?;
        self.sector_in_cluster += 1;
        self.written += self.buf_len as u32;
        self.buf = [0; 512];
        self.buf_len = 0;
        Ok(())
    }

    /// Flush the tail and publish the entry; returns the byte count.
    pub fn finish<D: BlockDevice>(mut self, vol: &mut Volume<D>) -> Result<u32, FsError> {
        self.flush(vol)?;
        vol.patch_entry(self.entry, self.first, self.written)?;
        vol.fsinfo_sync()?;
        Ok(self.written)
    }
}
