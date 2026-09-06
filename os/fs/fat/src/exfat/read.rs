//! Mounting, directory walking, path lookup, file reading and free
//! space for exFAT.

use thyra_hal::BlockDevice;

use super::{
    u64le, Extent, Volume, ATTR_DIR, ENTRY_BITMAP, ENTRY_FILE, ENTRY_LABEL, ENTRY_NAME,
    ENTRY_STREAM, ENTRY_UPCASE, FLAG_NOFAT, NAME_UNITS,
};
use crate::{u16le, u32le, Entry, FsError, NAME_MAX};

/// What the walker found, alongside the [`Entry`] it hands out.
pub(crate) struct Found {
    pub extent: Extent,
    pub attrs: u16,
    /// Where the set's file entry sits: the writer edits or erases
    /// sets in place from here.
    pub at: Pos,
    pub secondaries: u8,
}

/// One 32-byte directory slot: the cluster it is in, the sector within
/// that cluster, and the slot within that sector.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Pos {
    pub cluster: u32,
    pub sector: u32,
    pub index: usize,
}

/// A directory as the writer needs it: its extent, and where its own
/// entry set lives in its parent (`None` for the root), so growing it
/// can update its recorded length.
#[derive(Clone, Copy)]
pub(crate) struct DirRef {
    pub ext: Extent,
    pub set: Option<Pos>,
}

pub(crate) enum Located {
    Dir(DirRef),
    File(Extent),
}

impl<D: BlockDevice> Volume<D> {
    /// Mount the exFAT volume whose main boot sector is at `lba`.
    pub fn mount_at(mut dev: D, lba: u32) -> Result<Volume<D>, FsError> {
        let mut bs = [0u8; 512];
        dev.read_block(lba, &mut bs)?;
        if &bs[3..11] != b"EXFAT   " || bs[510] != 0x55 || bs[511] != 0xAA {
            return Err(FsError::NoFilesystem);
        }
        if bs[108] != 9 {
            return Err(FsError::Unsupported("exFAT sector size != 512"));
        }
        let spc_shift = bs[109];
        if spc_shift > 16 {
            return Err(FsError::Unsupported("exFAT cluster > 32 MiB"));
        }
        let fat_offset = u32le(&bs, 80);
        let fat_length = u32le(&bs, 84);
        let heap_offset = u32le(&bs, 88);
        let cluster_count = u32le(&bs, 92);
        let root = u32le(&bs, 96);
        let flags = u16le(&bs, 106);
        let num_fats = bs[110];
        if fat_offset == 0 || fat_length == 0 || heap_offset == 0 || cluster_count == 0 || root < 2
        {
            return Err(FsError::NoFilesystem);
        }
        // Two FATs is TexFAT territory; the active one is still a
        // plain FAT, so read whichever the flags name.
        let active = if num_fats == 2 { (flags & 1) as u32 } else { 0 };
        let none = Extent {
            first: 0,
            len: 0,
            nofat: true,
        };
        let mut v = Volume {
            dev,
            fat_start: lba + fat_offset + active * fat_length,
            heap_start: lba + heap_offset,
            spc_shift,
            cluster_count,
            root,
            bitmap: none,
            upcase: none,
            label: [0; NAME_MAX],
            label_len: 0,
            free_hint: None,
            upcase_cache: (0, 0),
            #[cfg(feature = "exfat-upcase-ram")]
            upcase_ram: [0; 65536],
        };
        // The root's own entries name the bitmap, the up-case table and
        // the label; the walk records them as it passes.
        let root_ext = v.root_extent();
        v.walk_dir(root_ext, None, |_, _, _| Ok(true))?;
        if v.bitmap.first < 2 {
            return Err(FsError::Corrupt); // no allocation bitmap
        }
        #[cfg(feature = "exfat-upcase-ram")]
        v.load_upcase_ram()?;
        Ok(v)
    }

    pub(crate) fn root_extent(&self) -> Extent {
        // The root is always FAT-chained; its length is the chain's.
        Extent {
            first: self.root,
            len: u64::MAX,
            nofat: false,
        }
    }

    /// Absolute LBA of a cluster's first sector.
    pub(crate) fn cluster_lba(&self, c: u32) -> Result<u32, FsError> {
        if c < 2 || c - 2 >= self.cluster_count {
            return Err(FsError::Corrupt);
        }
        Ok(self.heap_start + ((c - 2) << self.spc_shift))
    }

    /// One FAT entry, or `None` at end of chain.
    pub(crate) fn fat_next(&mut self, c: u32) -> Result<Option<u32>, FsError> {
        let byte = c as u64 * 4;
        let mut s = [0u8; 512];
        self.dev
            .read_block(self.fat_start + (byte / 512) as u32, &mut s)?;
        Ok(match u32le(&s, (byte % 512) as usize) {
            0xFFFF_FFFF => None,
            0 | 1 => return Err(FsError::Corrupt),
            n => Some(n),
        })
    }

    /// The cluster after `c` in `ext`, where `idx` is `c`'s index in
    /// the extent: contiguous extents count, chained ones ask the FAT.
    pub(crate) fn next_in(
        &mut self,
        ext: &Extent,
        c: u32,
        idx: u64,
    ) -> Result<Option<u32>, FsError> {
        if ext.nofat {
            let per = self.cluster_bytes() as u64;
            Ok(if (idx + 1) * per < ext.len {
                Some(c + 1)
            } else {
                None
            })
        } else {
            self.fat_next(c)
        }
    }

    // ---- up-casing --------------------------------------------------------

    /// The up-case of one UTF-16 unit. ASCII is fixed by the format;
    /// the rest comes from the volume's table.
    pub(crate) fn upcase(&mut self, unit: u16) -> Result<u16, FsError> {
        if unit < 0x80 {
            return Ok((unit as u8).to_ascii_uppercase() as u16);
        }
        #[cfg(feature = "exfat-upcase-ram")]
        {
            return Ok(self.upcase_ram[unit as usize]);
        }
        #[cfg(not(feature = "exfat-upcase-ram"))]
        {
            if self.upcase_cache.0 == unit && unit != 0 {
                return Ok(self.upcase_cache.1);
            }
            let up = self.upcase_from_disk(unit)?;
            self.upcase_cache = (unit, up);
            Ok(up)
        }
    }

    /// Walk the compressed table (a unit of 0xFFFF followed by a count
    /// means "that many identity entries") until it passes `unit`.
    #[cfg(not(feature = "exfat-upcase-ram"))]
    fn upcase_from_disk(&mut self, unit: u16) -> Result<u16, FsError> {
        let mut answer = unit; // beyond the table: identity
        self.for_each_table_unit(|logical, value| {
            if logical == unit as u32 {
                answer = value;
                false
            } else {
                logical < unit as u32
            }
        })?;
        Ok(answer)
    }

    #[cfg(feature = "exfat-upcase-ram")]
    fn load_upcase_ram(&mut self) -> Result<(), FsError> {
        for (i, slot) in self.upcase_ram.iter_mut().enumerate() {
            *slot = i as u16;
        }
        let mut table = [0u16; 0]; // placate the borrow checker below
        let _ = &mut table;
        let mut pairs = [(0u32, 0u16); 0];
        let _ = &mut pairs;
        // Decode into a local copy of the array, then move it in.
        let mut ram = [0u16; 65536];
        for (i, slot) in ram.iter_mut().enumerate() {
            *slot = i as u16;
        }
        self.for_each_table_unit(|logical, value| {
            if (logical as usize) < ram.len() {
                ram[logical as usize] = value;
            }
            true
        })?;
        self.upcase_ram = ram;
        Ok(())
    }

    /// Decode the on-disk up-case table, calling `f(logical, value)`
    /// for every entry it defines (identity runs expanded); `f` returns
    /// false to stop.
    fn for_each_table_unit(&mut self, mut f: impl FnMut(u32, u16) -> bool) -> Result<(), FsError> {
        let ext = self.upcase;
        if ext.first < 2 {
            return Ok(());
        }
        let mut c = ext.first;
        let mut idx = 0u64;
        let mut remaining = ext.len;
        let mut logical = 0u32;
        let mut pending_run = false;
        let mut s = [0u8; 512];
        while remaining > 0 {
            let base = self.cluster_lba(c)?;
            for sec in 0..(1u32 << self.spc_shift) {
                if remaining == 0 {
                    break;
                }
                self.dev.read_block(base + sec, &mut s)?;
                let take = remaining.min(512) as usize;
                for k in (0..take & !1).step_by(2) {
                    let unit = u16le(&s, k);
                    if pending_run {
                        // `unit` entries of identity.
                        for _ in 0..unit {
                            if !f(logical, logical as u16) {
                                return Ok(());
                            }
                            logical += 1;
                        }
                        pending_run = false;
                    } else if unit == 0xFFFF {
                        pending_run = true;
                    } else {
                        if !f(logical, unit) {
                            return Ok(());
                        }
                        logical += 1;
                    }
                }
                remaining -= take as u64;
            }
            if remaining > 0 {
                c = self.next_in(&ext, c, idx)?.ok_or(FsError::Corrupt)?;
                idx += 1;
            }
        }
        Ok(())
    }

    /// Up-case a whole name in place.
    pub(crate) fn upcase_units(&mut self, units: &mut [u16]) -> Result<(), FsError> {
        for u in units.iter_mut() {
            *u = self.upcase(*u)?;
        }
        Ok(())
    }

    // ---- directories --------------------------------------------------------

    /// Iterate the entry sets of `dir`. `wanted` is an up-cased name to
    /// match; `f` gets each file or directory as an [`Entry`], what was
    /// found about it, and whether it matched. `f` returns false to
    /// stop. Bitmap, up-case and label entries met on the way are
    /// recorded in the volume.
    pub(crate) fn walk_dir(
        &mut self,
        dir: Extent,
        wanted: Option<&[u16]>,
        mut f: impl FnMut(&Entry, &Found, bool) -> Result<bool, FsError>,
    ) -> Result<bool, FsError> {
        let mut s = [0u8; 512];
        let mut c = dir.first;
        let mut idx = 0u64;
        let mut hops = 0u32;
        // The set being assembled.
        let mut units = [0u16; NAME_UNITS];
        let mut have = 0usize;
        let mut want_units = 0usize;
        let mut left: u8 = 0; // secondaries still to come
        let mut attrs = 0u16;
        let mut extent = Extent {
            first: 0,
            len: 0,
            nofat: true,
        };
        let mut set_at = Pos {
            cluster: 0,
            sector: 0,
            index: 0,
        };
        let mut set_secondaries = 0u8;
        let mut in_set = false;
        loop {
            hops += 1;
            if hops > self.cluster_count.max(1) {
                return Err(FsError::Corrupt);
            }
            let base = self.cluster_lba(c)?;
            for sec in 0..(1u32 << self.spc_shift) {
                self.dev.read_block(base + sec, &mut s)?;
                for (n, e) in s.chunks_exact(32).enumerate() {
                    let t = e[0];
                    if t == 0x00 {
                        return Ok(false); // end of directory
                    }
                    if t & 0x80 == 0 {
                        in_set = false; // deleted or unused
                        continue;
                    }
                    match t {
                        ENTRY_BITMAP => {
                            self.bitmap = Extent {
                                first: u32le(e, 20),
                                len: u64le(e, 24),
                                nofat: true,
                            };
                        }
                        ENTRY_UPCASE => {
                            self.upcase = Extent {
                                first: u32le(e, 20),
                                len: u64le(e, 24),
                                nofat: true,
                            };
                        }
                        ENTRY_LABEL => {
                            let n = (e[1] as usize).min(11);
                            let mut lu = [0u16; 11];
                            for (i, u) in lu.iter_mut().enumerate().take(n) {
                                *u = u16le(e, 2 + 2 * i);
                            }
                            let mut name = [0u8; NAME_MAX];
                            let len = super::units_to_entry_name(&lu[..n], &mut name);
                            self.set_label(&name, len);
                        }
                        ENTRY_FILE => {
                            in_set = true;
                            left = e[1];
                            set_secondaries = e[1];
                            attrs = u16le(e, 4);
                            have = 0;
                            want_units = 0;
                            set_at = Pos {
                                cluster: c,
                                sector: sec,
                                index: n,
                            };
                        }
                        ENTRY_STREAM if in_set => {
                            extent = Extent {
                                first: u32le(e, 20),
                                len: u64le(e, 24),
                                nofat: e[1] & FLAG_NOFAT != 0,
                            };
                            want_units = (e[3] as usize).min(NAME_UNITS);
                            left = left.saturating_sub(1);
                        }
                        ENTRY_NAME if in_set => {
                            for k in 0..15 {
                                if have < want_units {
                                    units[have] = u16le(e, 2 + 2 * k);
                                    have += 1;
                                }
                            }
                            left = left.saturating_sub(1);
                            if left == 0 {
                                in_set = false;
                                let matched = match wanted {
                                    Some(w) => self.names_equal(&units[..have], w)?,
                                    None => false,
                                };
                                let entry = Self::entry_from(&units[..have], attrs, extent.len);
                                let found = Found {
                                    extent,
                                    attrs,
                                    at: set_at,
                                    secondaries: set_secondaries,
                                };
                                if !f(&entry, &found, matched)? {
                                    return Ok(true);
                                }
                            }
                        }
                        _ => {
                            // Vendor or unknown secondaries: count them.
                            if in_set && t & 0x40 != 0 {
                                left = left.saturating_sub(1);
                            }
                        }
                    }
                }
            }
            match self.next_in(&dir, c, idx)? {
                Some(next) => {
                    c = next;
                    idx += 1;
                }
                None => return Ok(false),
            }
        }
    }

    /// Case-insensitive name comparison: `name` raw, `wanted` up-cased.
    fn names_equal(&mut self, name: &[u16], wanted: &[u16]) -> Result<bool, FsError> {
        if name.len() != wanted.len() {
            return Ok(false);
        }
        for (a, b) in name.iter().zip(wanted) {
            if self.upcase(*a)? != *b {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn root_dir(&self) -> DirRef {
        DirRef {
            ext: self.root_extent(),
            set: None,
        }
    }

    /// Find `name` (up-cased by this call) in `dir`.
    pub(crate) fn find_in(&mut self, dir: DirRef, name: &str) -> Result<Option<Found>, FsError> {
        let mut wanted = [0u16; NAME_UNITS];
        let n = super::str_to_units(name, &mut wanted).ok_or(FsError::NotFound)?;
        self.upcase_units(&mut wanted[..n])?;
        let mut found = None;
        self.walk_dir(dir.ext, Some(&wanted[..n]), |_, f, matched| {
            if matched {
                found = Some(Found {
                    extent: f.extent,
                    attrs: f.attrs,
                    at: f.at,
                    secondaries: f.secondaries,
                });
                return Ok(false);
            }
            Ok(true)
        })?;
        Ok(found)
    }

    pub(crate) fn resolve(&mut self, path: &str) -> Result<Located, FsError> {
        let mut here = Located::Dir(self.root_dir());
        for comp in path.split('/').filter(|c| !c.is_empty()) {
            let dir = match here {
                Located::Dir(d) => d,
                Located::File(_) => return Err(FsError::NotADirectory),
            };
            let f = self.find_in(dir, comp)?.ok_or(FsError::NotFound)?;
            here = if f.attrs & ATTR_DIR != 0 {
                Located::Dir(DirRef {
                    ext: f.extent,
                    set: Some(f.at),
                })
            } else {
                Located::File(f.extent)
            };
        }
        Ok(here)
    }

    /// Split "/a/b/name" into the directory holding it and "name".
    pub(crate) fn resolve_parent<'a>(
        &mut self,
        path: &'a str,
    ) -> Result<(DirRef, &'a str), FsError> {
        let path = path.trim_end_matches('/');
        let (parent, base) = match path.rfind('/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => ("", path),
        };
        if base.is_empty() || base == "." || base == ".." {
            return Err(FsError::NotFound);
        }
        match self.resolve(parent)? {
            Located::Dir(d) => Ok((d, base)),
            Located::File(_) => Err(FsError::NotADirectory),
        }
    }

    /// List a directory, calling `f` for every entry.
    pub fn list(&mut self, path: &str, mut f: impl FnMut(&Entry)) -> Result<(), FsError> {
        let dir = match self.resolve(path)? {
            Located::Dir(d) => d,
            Located::File(_) => return Err(FsError::NotADirectory),
        };
        self.walk_dir(dir.ext, None, |e, _, _| {
            f(e);
            Ok(true)
        })
        .map(|_| ())
    }

    /// Stream a file's contents to `f` in chunks; `f` returns false to
    /// stop early. Returns the file's size, saturated at 4 GiB.
    pub fn read_with(
        &mut self,
        path: &str,
        mut f: impl FnMut(&[u8]) -> bool,
    ) -> Result<u32, FsError> {
        let ext = match self.resolve(path)? {
            Located::Dir(_) => return Err(FsError::IsADirectory),
            Located::File(e) => e,
        };
        let size = ext.len.min(u32::MAX as u64) as u32;
        if ext.len == 0 || ext.first < 2 {
            return Ok(size);
        }
        let mut remaining = ext.len;
        let mut c = ext.first;
        let mut idx = 0u64;
        let mut s = [0u8; 512];
        'chain: while remaining > 0 {
            let base = self.cluster_lba(c)?;
            for sec in 0..(1u32 << self.spc_shift) {
                if remaining == 0 {
                    break;
                }
                self.dev.read_block(base + sec, &mut s)?;
                let take = remaining.min(512) as usize;
                if !f(&s[..take]) {
                    break 'chain;
                }
                remaining -= take as u64;
            }
            if remaining > 0 {
                c = self.next_in(&ext, c, idx)?.ok_or(FsError::Corrupt)?;
                idx += 1;
            }
        }
        Ok(size)
    }

    // ---- free space -----------------------------------------------------------

    /// Free clusters: counted from the bitmap once, maintained after.
    pub fn free_clusters(&mut self) -> Result<u32, FsError> {
        if let Some(f) = self.free_hint {
            return Ok(f);
        }
        let f = self.count_free_clusters()?;
        self.free_hint = Some(f);
        Ok(f)
    }

    /// Free clusters by reading the whole allocation bitmap: one bit
    /// per cluster from cluster 2, least significant bit first.
    pub fn count_free_clusters(&mut self) -> Result<u32, FsError> {
        let ext = self.bitmap;
        let mut bits_left = self.cluster_count as u64;
        let mut free = 0u32;
        let mut c = ext.first;
        let mut idx = 0u64;
        let mut remaining = ext.len;
        let mut s = [0u8; 512];
        while bits_left > 0 && remaining > 0 {
            let base = self.cluster_lba(c)?;
            for sec in 0..(1u32 << self.spc_shift) {
                if bits_left == 0 || remaining == 0 {
                    break;
                }
                self.dev.read_block(base + sec, &mut s)?;
                let take = remaining.min(512) as usize;
                for &b in &s[..take] {
                    let n = bits_left.min(8) as u32;
                    if n == 0 {
                        break;
                    }
                    let mask = if n == 8 { 0xFF } else { (1u8 << n) - 1 };
                    free += (!b & mask).count_ones();
                    bits_left -= n as u64;
                }
                remaining -= take as u64;
            }
            if bits_left > 0 && remaining > 0 {
                c = self.next_in(&ext, c, idx)?.ok_or(FsError::Corrupt)?;
                idx += 1;
            }
        }
        Ok(free)
    }
}
