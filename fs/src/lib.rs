//! A read-only FAT16/FAT32 filesystem over any [`BlockDevice`], written
//! from scratch like everything else here: no allocation, no
//! dependencies, 512-byte sectors, long file names supported. The crate
//! is host-testable (`cargo test -p thyra-fs`), and [`mkfs`] can lay
//! down a small demo volume so a factory-blank eMMC has something to
//! prove the reader against.
//!
//! Out of scope for now: writing files (mkfs writes raw sectors, not
//! files into a live volume), FAT12 (pre-32 MB media) and exFAT (SDXC
//! cards); each is detected and reported rather than misread.

#![cfg_attr(not(test), no_std)]

pub mod mkfs;
mod write;

pub use write::FileWriter;

use thyra_hal::{BlockDevice, BusError};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsError {
    Io(BusError),
    /// No FAT boot sector or partition found where one was expected.
    NoFilesystem,
    /// Recognized but out of scope (FAT12, exFAT, exotic sector size).
    Unsupported(&'static str),
    NotFound,
    NotADirectory,
    IsADirectory,
    /// A cluster chain pointed outside the volume (corrupt FAT).
    Corrupt,
    /// No free cluster, or no room left in a fixed-size directory.
    Full,
    /// A directory being removed still holds entries.
    NotEmpty,
}

impl From<BusError> for FsError {
    fn from(e: BusError) -> FsError {
        FsError::Io(e)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FatKind {
    Fat16,
    Fat32,
}

/// Longest name this crate reproduces (FAT's own limit is 255 UTF-16
/// units; non-ASCII units print as '?').
pub const NAME_MAX: usize = 64;

/// One directory entry as handed to [`Volume::list`] callbacks.
pub struct Entry {
    pub name: [u8; NAME_MAX],
    pub name_len: usize,
    /// The 8.3 alias when the display name is a long name (so lookups
    /// by either spelling work); empty otherwise.
    pub alias: [u8; 12],
    pub alias_len: usize,
    pub is_dir: bool,
    pub size: u32,
}

impl Entry {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }

    fn matches(&self, wanted: &str) -> bool {
        if self.name().eq_ignore_ascii_case(wanted) {
            return true;
        }
        self.alias_len > 0
            && core::str::from_utf8(&self.alias[..self.alias_len])
                .map(|a| a.eq_ignore_ascii_case(wanted))
                .unwrap_or(false)
    }
}

/// Where a directory's entries live.
#[derive(Clone, Copy)]
enum Dir {
    /// FAT16 root: a fixed linear run of sectors.
    Linear { start: u32, sectors: u32 },
    /// Any other directory: a cluster chain.
    Chain(u32),
}

pub struct Volume<D: BlockDevice> {
    dev: D,
    kind: FatKind,
    sectors_per_cluster: u32,
    /// Absolute LBAs (partition offset already applied).
    fat_start: u32,
    data_start: u32,
    root: Dir,
    total_clusters: u32,
    label: [u8; 11],
    /// For updating every FAT copy on writes.
    num_fats: u32,
    fat_size: u32,
    /// Where the free-cluster scan resumes (avoids rescanning the
    /// low FAT on every allocation of a growing file).
    alloc_hint: u32,
    /// FAT32's FSInfo sector (absolute LBA), when the volume has a
    /// valid one. Other operating systems read the free count and the
    /// next-free hint from it, so every write here keeps it current.
    fsinfo: Option<u32>,
    /// Free clusters, when known: FSInfo's count at mount (if it was
    /// not "unknown"), or the first full scan's result; maintained by
    /// every allocation and free afterwards.
    free_hint: Option<u32>,
}

fn u16le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn u32le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

impl<D: BlockDevice> Volume<D> {
    /// Mount the device: try the MBR's first FAT partition, then the
    /// whole device as one volume ("superfloppy", how cards ship less
    /// often than you'd hope).
    pub fn mount(mut dev: D) -> Result<Volume<D>, FsError> {
        let mut sector = [0u8; 512];
        dev.read_block(0, &mut sector)?;
        if sector[510] != 0x55 || sector[511] != 0xAA {
            return Err(FsError::NoFilesystem);
        }
        // An MBR and a boot sector share the 55AA signature; partition
        // entries with a known FAT type and a sane start tell them apart.
        for entry in 0..4 {
            let e = 446 + entry * 16;
            let ptype = sector[e + 4];
            let lba = u32le(&sector, e + 8);
            if matches!(ptype, 0x01 | 0x04 | 0x06 | 0x0B | 0x0C | 0x0E) && lba != 0 {
                return Self::mount_at(dev, lba);
            }
            if ptype == 0x07 {
                return Err(FsError::Unsupported("exFAT/NTFS partition"));
            }
        }
        Self::mount_at(dev, 0)
    }

    /// Mount the volume whose boot sector is at `lba`.
    pub fn mount_at(mut dev: D, lba: u32) -> Result<Volume<D>, FsError> {
        let mut bs = [0u8; 512];
        dev.read_block(lba, &mut bs)?;
        if bs[510] != 0x55 || bs[511] != 0xAA {
            return Err(FsError::NoFilesystem);
        }
        if &bs[3..11] == b"EXFAT   " {
            return Err(FsError::Unsupported("exFAT"));
        }
        let bytes_per_sector = u16le(&bs, 11);
        let sectors_per_cluster = bs[13] as u32;
        if bytes_per_sector != 512 {
            return Err(FsError::Unsupported("sector size != 512"));
        }
        if sectors_per_cluster == 0 || !sectors_per_cluster.is_power_of_two() {
            return Err(FsError::NoFilesystem);
        }
        let reserved = u16le(&bs, 14) as u32;
        let num_fats = bs[16] as u32;
        let root_entries = u16le(&bs, 17) as u32;
        let total_sectors = match u16le(&bs, 19) {
            0 => u32le(&bs, 32),
            n => n as u32,
        };
        let fat_size = match u16le(&bs, 22) {
            0 => u32le(&bs, 36), // FAT32 keeps it in the extended BPB
            n => n as u32,
        };
        if reserved == 0 || num_fats == 0 || fat_size == 0 {
            return Err(FsError::NoFilesystem);
        }

        let root_sectors = (root_entries * 32).div_ceil(512);
        let fat_start = lba + reserved;
        let root_start = fat_start + num_fats * fat_size;
        let data_start = root_start + root_sectors;
        let total_clusters = (total_sectors - (data_start - lba)) / sectors_per_cluster;

        let (kind, root) = if total_clusters < 4085 {
            return Err(FsError::Unsupported("FAT12 (media < 32 MB)"));
        } else if total_clusters < 65525 {
            (FatKind::Fat16, Dir::Linear { start: root_start, sectors: root_sectors })
        } else {
            (FatKind::Fat32, Dir::Chain(u32le(&bs, 44)))
        };
        let mut label = [b' '; 11];
        let label_off = if kind == FatKind::Fat32 { 71 } else { 43 };
        label.copy_from_slice(&bs[label_off..label_off + 11]);

        // FSInfo: trusted when its signatures hold and its numbers are
        // inside the volume. "Unknown" (all ones) leaves the count to
        // the first scan, which then repairs the sector.
        let mut fsinfo = None;
        let mut free_hint = None;
        let mut alloc_hint = 2;
        if kind == FatKind::Fat32 {
            let sector = u16le(&bs, 48) as u32;
            if sector != 0 && sector < reserved {
                let mut fi = [0u8; 512];
                dev.read_block(lba + sector, &mut fi)?;
                if u32le(&fi, 0) == 0x4161_5252
                    && u32le(&fi, 484) == 0x6141_7272
                    && fi[510] == 0x55
                    && fi[511] == 0xAA
                {
                    fsinfo = Some(lba + sector);
                    let free = u32le(&fi, 488);
                    if free <= total_clusters {
                        free_hint = Some(free);
                    }
                    let next = u32le(&fi, 492);
                    if (2..2 + total_clusters).contains(&next) {
                        alloc_hint = next;
                    }
                }
            }
        }

        Ok(Volume {
            dev,
            kind,
            sectors_per_cluster,
            fat_start,
            data_start,
            root,
            total_clusters,
            label,
            num_fats,
            fat_size,
            alloc_hint,
            fsinfo,
            free_hint,
        })
    }

    pub fn kind(&self) -> FatKind {
        self.kind
    }

    /// The volume label from the boot sector, trimmed.
    pub fn label(&self) -> &str {
        core::str::from_utf8(&self.label).unwrap_or("").trim_end()
    }

    pub fn cluster_bytes(&self) -> u32 {
        self.sectors_per_cluster * 512
    }

    /// List a directory, calling `f` for every entry.
    pub fn list(&mut self, path: &str, mut f: impl FnMut(&Entry)) -> Result<(), FsError> {
        let dir = match self.resolve(path)? {
            Located::Dir(d) => d,
            Located::File { .. } => return Err(FsError::NotADirectory),
        };
        self.walk_dir(dir, |e, _| {
            f(e);
            Ok(true)
        })
        .map(|_| ())
    }

    /// Stream a file's contents to `f` in chunks; `f` returns false to
    /// stop early. Returns the file's total size.
    pub fn read_with(
        &mut self,
        path: &str,
        mut f: impl FnMut(&[u8]) -> bool,
    ) -> Result<u32, FsError> {
        let (mut cluster, size) = match self.resolve(path)? {
            Located::Dir(_) => return Err(FsError::IsADirectory),
            Located::File { cluster, size } => (cluster, size),
        };
        let mut remaining = size as usize;
        let mut sector = [0u8; 512];
        'chain: while remaining > 0 {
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
                if !f(&sector[..take]) {
                    break 'chain;
                }
                remaining -= take;
            }
            if remaining > 0 {
                cluster = match self.next_cluster(cluster)? {
                    Some(c) => c,
                    None => return Err(FsError::Corrupt), // chain ended early
                };
            }
        }
        Ok(size)
    }

    // ---- internals ---------------------------------------------------------

    fn next_cluster(&mut self, cluster: u32) -> Result<Option<u32>, FsError> {
        let mut sector = [0u8; 512];
        match self.kind {
            FatKind::Fat16 => {
                let byte = cluster * 2;
                self.dev.read_block(self.fat_start + byte / 512, &mut sector)?;
                let v = u16le(&sector, (byte % 512) as usize) as u32;
                Ok(match v {
                    0xFFF8..=0xFFFF => None,
                    0 | 1 => return Err(FsError::Corrupt),
                    c => Some(c),
                })
            }
            FatKind::Fat32 => {
                let byte = cluster * 4;
                self.dev.read_block(self.fat_start + byte / 512, &mut sector)?;
                let v = u32le(&sector, (byte % 512) as usize) & 0x0FFF_FFFF;
                Ok(match v {
                    0x0FFF_FFF8..=0x0FFF_FFFF => None,
                    0 | 1 => return Err(FsError::Corrupt),
                    c => Some(c),
                })
            }
        }
    }

    /// Iterate the raw 32-byte entries of `dir`, assembling long names,
    /// and hand each real entry (plus its first cluster) to `f`; `f`
    /// returns false to stop. Returns whether iteration was stopped.
    fn walk_dir(
        &mut self,
        dir: Dir,
        mut f: impl FnMut(&Entry, u32) -> Result<bool, FsError>,
    ) -> Result<bool, FsError> {
        let mut lfn = LfnAssembler::new();
        let mut sector = [0u8; 512];
        let mut chain = dir;
        // Bounded like free_chain: a corrupt FAT can loop a directory
        // chain back on itself, and an unbounded walk then wedges
        // every ls and path lookup forever.
        let mut hops = 0u32;
        loop {
            hops += 1;
            if hops > self.total_clusters.max(1) {
                return Err(FsError::Corrupt);
            }
            let (first, count) = match chain {
                Dir::Linear { start, sectors } => (start, sectors),
                Dir::Chain(c) => {
                    if c < 2 || c - 2 >= self.total_clusters {
                        return Err(FsError::Corrupt);
                    }
                    (self.data_start + (c - 2) * self.sectors_per_cluster, self.sectors_per_cluster)
                }
            };
            for s in 0..count {
                self.dev.read_block(first + s, &mut sector)?;
                for e in sector.chunks_exact(32) {
                    match e[0] {
                        0x00 => return Ok(false), // end of directory
                        0xE5 => {
                            lfn.reset();
                            continue;
                        }
                        _ => {}
                    }
                    let attr = e[11];
                    if attr & 0x0F == 0x0F {
                        lfn.take(e);
                        continue;
                    }
                    if attr & 0x08 != 0 {
                        lfn.reset(); // volume label
                        continue;
                    }
                    let mut entry = Entry {
                        name: [0; NAME_MAX],
                        name_len: 0,
                        alias: [0; 12],
                        alias_len: 0,
                        is_dir: attr & 0x10 != 0,
                        size: u32le(e, 28),
                    };
                    if lfn.finish(e, &mut entry) {
                        // Keep the 8.3 alias reachable alongside the
                        // long name.
                        let (mut buf, mut len) = ([0u8; 12], 0);
                        format_short(e, &mut buf, &mut len);
                        entry.alias = buf;
                        entry.alias_len = len;
                    } else {
                        let (mut buf, mut len) = ([0u8; 12], 0);
                        format_short(e, &mut buf, &mut len);
                        entry.name[..len].copy_from_slice(&buf[..len]);
                        entry.name_len = len;
                    }
                    let cluster = (u16le(e, 20) as u32) << 16 | u16le(e, 26) as u32;
                    if !f(&entry, cluster)? {
                        return Ok(true);
                    }
                }
            }
            match chain {
                Dir::Linear { .. } => return Ok(false),
                Dir::Chain(c) => match self.next_cluster(c)? {
                    Some(next) => chain = Dir::Chain(next),
                    None => return Ok(false),
                },
            }
        }
    }

    fn resolve(&mut self, path: &str) -> Result<Located, FsError> {
        let root = self.root;
        let mut here = Located::Dir(root);
        for comp in path.split('/').filter(|c| !c.is_empty()) {
            let dir = match here {
                Located::Dir(d) => d,
                Located::File { .. } => return Err(FsError::NotADirectory),
            };
            let mut found = None;
            self.walk_dir(dir, |e, cluster| {
                if e.matches(comp) {
                    found = Some(if e.is_dir {
                        // A ".." entry with cluster 0 names the root.
                        if cluster == 0 {
                            Located::Dir(root)
                        } else {
                            Located::Dir(Dir::Chain(cluster))
                        }
                    } else {
                        Located::File { cluster, size: e.size }
                    });
                    return Ok(false);
                }
                Ok(true)
            })?;
            here = found.ok_or(FsError::NotFound)?;
        }
        Ok(here)
    }
}

enum Located {
    Dir(Dir),
    File { cluster: u32, size: u32 },
}

/// Format an 8.3 entry's name the way humans expect: lowercased, with
/// the dot restored ("README.TXT" is stored as "README  TXT").
fn format_short(e: &[u8], buf: &mut [u8; 12], len: &mut usize) {
    let mut push = |b: u8, len: &mut usize| {
        if *len < 12 {
            buf[*len] = b.to_ascii_lowercase();
            *len += 1;
        }
    };
    // 0x05 in the first byte escapes a real 0xE5.
    let first = if e[0] == 0x05 { 0xE5 } else { e[0] };
    push(first, len);
    for &b in &e[1..8] {
        if b != b' ' {
            push(b, len);
        }
    }
    if e[8..11] != [b' '; 3] {
        push(b'.', len);
        for &b in &e[8..11] {
            if b != b' ' {
                push(b, len);
            }
        }
    }
}

/// Long names arrive as 0x0F entries *before* their 8.3 entry, last
/// piece first, 13 UTF-16 units each, protected by a checksum of the
/// short name they belong to.
struct LfnAssembler {
    buf: [u8; NAME_MAX],
    len: usize,
    checksum: u8,
    valid: bool,
}

impl LfnAssembler {
    fn new() -> LfnAssembler {
        LfnAssembler { buf: [0; NAME_MAX], len: 0, checksum: 0, valid: false }
    }

    fn reset(&mut self) {
        self.valid = false;
        self.len = 0;
    }

    fn take(&mut self, e: &[u8]) {
        let ord = e[0];
        if ord & 0x40 != 0 {
            // Last (highest) piece comes first: start fresh.
            self.buf = [0; NAME_MAX];
            self.checksum = e[13];
            self.valid = true;
            self.len = 0;
        } else if !self.valid || e[13] != self.checksum {
            self.valid = false;
            return;
        }
        let index = ((ord & 0x3F) as usize).saturating_sub(1);
        // The 13 UTF-16 units live at three disjoint offset runs.
        const OFFS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
        for (i, off) in OFFS.iter().enumerate() {
            let unit = u16le(e, *off);
            let pos = index * 13 + i;
            if pos >= NAME_MAX {
                continue;
            }
            let b = match unit {
                0x0000 | 0xFFFF => 0, // terminator/padding
                0x0001..=0x007F => unit as u8,
                _ => b'?',
            };
            self.buf[pos] = b;
            if b != 0 && pos + 1 > self.len {
                self.len = pos + 1;
            }
        }
    }

    /// Called on the 8.3 entry that follows; fills `out` and reports
    /// whether a valid long name was pending for it.
    fn finish(&mut self, e: &[u8], out: &mut Entry) -> bool {
        let ok = self.valid && self.len > 0 && checksum(&e[..11]) == self.checksum;
        if ok {
            out.name[..self.len].copy_from_slice(&self.buf[..self.len]);
            out.name_len = self.len;
        }
        self.reset();
        ok
    }
}

pub(crate) fn checksum(short: &[u8]) -> u8 {
    let mut sum: u8 = 0;
    for &b in short {
        sum = (sum >> 1).wrapping_add((sum & 1) << 7).wrapping_add(b);
    }
    sum
}

#[cfg(test)]
mod tests;
