//! Writes: commits to a metadata log, compaction into the sibling
//! block when a log fills, directory splitting when even a compacted
//! log would not fit, files inline or as skip lists, and the file
//! operations built on those.
//!
//! Crash honesty: a commit is not a commit until its CRC lands, so a
//! power cut leaves the previous state. A new file's entry is
//! published empty and gets its data in `finish`; blocks written but
//! never published are simply unreferenced and come back as free on
//! the next mount, because the used map is rebuilt from the tree.

use thyra_hal::Flash;

use super::read::{Data, Found, Located};
use crate::{crc32, tag, FsError, Mdir, Volume, BLOCK_NULL, NAME_MAX};

/// Files up to this many bytes live in the metadata log itself; the
/// reference caches inline files whole, so this stays small.
pub(crate) const INLINE_MAX: u32 = 64;

/// Where an attribute's bytes come from.
#[derive(Clone, Copy)]
pub(crate) enum Src<'a> {
    Bytes(&'a [u8]),
    /// Copied out of another metadata block (compaction, rename).
    Block { block: u32, off: u32, len: u32 },
}

impl Src<'_> {
    fn len(&self) -> u32 {
        match self {
            Src::Bytes(b) => b.len() as u32,
            Src::Block { len, .. } => *len,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Attr<'a> {
    pub tag: u32,
    pub src: Src<'a>,
}

impl<'a> Attr<'a> {
    pub fn new(tag: u32, src: Src<'a>) -> Self {
        Attr { tag, src }
    }
    fn dsize(&self) -> u32 {
        4 + self.src.len()
    }
}

/// A commit in progress on one block.
struct Commit {
    block: u32,
    off: u32,
    ptag: u32,
    crc: u32,
}

impl<F: Flash> Volume<F> {
    // ---- blocks ------------------------------------------------------------------

    /// One unused block, marked used; erased by whoever writes it.
    pub(crate) fn alloc(&mut self) -> Result<u32, FsError> {
        for i in 0..self.block_count {
            let b = (self.cursor + i) % self.block_count;
            if !self.is_used(b) {
                self.mark(b, true);
                self.cursor = (b + 1) % self.block_count;
                return Ok(b);
            }
        }
        Err(FsError::Full)
    }

    fn program(&mut self, block: u32, off: u32, data: &[u8]) -> Result<(), FsError> {
        if block == self.cache_block {
            self.cache_block = BLOCK_NULL;
        }
        self.dev.program(block, off, data)?;
        Ok(())
    }

    fn erase(&mut self, block: u32) -> Result<(), FsError> {
        if block == self.cache_block {
            self.cache_block = BLOCK_NULL;
        }
        self.dev.erase(block)?;
        Ok(())
    }

    // ---- commits ---------------------------------------------------------------

    /// Append one attribute to an open commit.
    fn commit_attr(&mut self, c: &mut Commit, a: &Attr) -> Result<(), FsError> {
        let raw = (a.tag ^ c.ptag).to_be_bytes();
        self.program(c.block, c.off, &raw)?;
        c.crc = crc32(c.crc, &raw);
        c.off += 4;
        match a.src {
            Src::Bytes(b) => {
                if !b.is_empty() {
                    self.program(c.block, c.off, b)?;
                    c.crc = crc32(c.crc, b);
                    c.off += b.len() as u32;
                }
            }
            Src::Block { block, off, len } => {
                let mut buf = [0u8; 64];
                let mut done = 0;
                while done < len {
                    let n = (len - done).min(64) as usize;
                    self.read(block, off + done, &mut buf[..n])?;
                    self.program(c.block, c.off, &buf[..n])?;
                    c.crc = crc32(c.crc, &buf[..n]);
                    c.off += n as u32;
                    done += n as u32;
                }
            }
        }
        c.ptag = a.tag;
        Ok(())
    }

    /// Seal an open commit: the CRC tag, then the CRC. Returns the tag
    /// that ends the log, in the form the backward walk expects.
    fn commit_crc(&mut self, c: &mut Commit) -> Result<u32, FsError> {
        // The low chunk bit records which way the next tag's valid bit
        // was found lying, so a torn later commit is recognised.
        let mut next = [0xffu8; 4];
        if c.off + 12 <= self.block_size {
            self.read(c.block, c.off + 8, &mut next)?;
        }
        let reset = (!u32::from_be_bytes(next)) >> 31;
        let t = tag::mk(tag::CRC + reset, 0x3ff, 4);
        let raw = (t ^ c.ptag).to_be_bytes();
        c.crc = crc32(c.crc, &raw);
        self.program(c.block, c.off, &raw)?;
        self.program(c.block, c.off + 4, &c.crc.to_le_bytes())?;
        c.off += 8;
        c.ptag = t ^ (reset << 31);
        c.crc = 0xffff_ffff;
        Ok(c.ptag)
    }

    fn attrs_size(attrs: &[Attr]) -> u32 {
        attrs.iter().map(Attr::dsize).sum::<u32>() + 8
    }

    /// Apply `attrs` to the log's bookkeeping.
    fn track(m: &mut Mdir, attrs: &[Attr]) {
        for a in attrs {
            let t = a.tag;
            if tag::type1(t) == tag::NAME && tag::id(t) < 0x3ff && tag::id(t) >= m.count {
                m.count = tag::id(t) + 1;
            }
            match tag::type1(t) {
                tag::SPLICE => m.count = (m.count as i32 + tag::splice(t)).max(0) as u32,
                tag::TAIL => {
                    m.split = tag::chunk(t) & 1 != 0;
                    if let Src::Bytes(b) = a.src {
                        if b.len() == 8 {
                            m.tail = [crate::u32le(&b[0..]), crate::u32le(&b[4..])];
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Append a commit to `m`'s current block. Fails with `Full` when
    /// it does not fit; callers compact first.
    fn append(&mut self, m: &mut Mdir, attrs: &[Attr]) -> Result<(), FsError> {
        if m.off + Self::attrs_size(attrs) > self.block_size {
            return Err(FsError::Full);
        }
        let mut c = Commit { block: m.pair[0], off: m.off, ptag: m.etag, crc: 0xffff_ffff };
        for a in attrs {
            self.commit_attr(&mut c, a)?;
        }
        m.etag = self.commit_crc(&mut c)?;
        m.off = c.off;
        Self::track(m, attrs);
        Ok(())
    }

    /// Write a fresh log into `block` (erased here): the revision, the
    /// entries `begin..end` of `from` renumbered from 0, then `tail`.
    fn write_fresh(
        &mut self,
        block: u32,
        rev: u32,
        from: Option<&Mdir>,
        begin: u32,
        end: u32,
        tail: [u32; 2],
        split: bool,
    ) -> Result<Mdir, FsError> {
        self.erase(block)?;
        let revb = rev.to_le_bytes();
        self.program(block, 0, &revb)?;
        let mut c = Commit { block, off: 4, ptag: 0xffff_ffff, crc: crc32(0xffff_ffff, &revb) };
        if let Some(src) = from {
            for id in begin..end {
                let nid = id - begin;
                if let Some((t, off)) = self.get(src, tag::mk(0x700, 0x3ff, 0), tag::mk(tag::NAME, id, 0))? {
                    let a = Attr::new(
                        tag::mk(tag::typ(t), nid, tag::size(t)),
                        Src::Block { block: src.pair[0], off, len: tag::size(t) },
                    );
                    self.commit_attr(&mut c, &a)?;
                }
                if let Some((t, off)) = self.get(src, tag::mk(0x700, 0x3ff, 0), tag::mk(tag::STRUCT, id, 0))? {
                    let a = Attr::new(
                        tag::mk(tag::typ(t), nid, tag::size(t)),
                        Src::Block { block: src.pair[0], off, len: tag::size(t) },
                    );
                    self.commit_attr(&mut c, &a)?;
                }
            }
        }
        if tail[0] != BLOCK_NULL {
            let mut b = [0u8; 8];
            b[0..4].copy_from_slice(&tail[0].to_le_bytes());
            b[4..8].copy_from_slice(&tail[1].to_le_bytes());
            let kind = if split { tag::HARDTAIL } else { tag::SOFTTAIL };
            let a = Attr::new(tag::mk(kind, 0x3ff, 8), Src::Bytes(&b));
            self.commit_attr(&mut c, &a)?;
        }
        let etag = self.commit_crc(&mut c)?;
        Ok(Mdir { pair: [block, BLOCK_NULL], rev, off: c.off, etag, count: end - begin, tail, split })
    }

    /// Bytes the live entries `begin..end` of `m` take when rewritten.
    fn live_size(&mut self, m: &Mdir, begin: u32, end: u32) -> Result<u32, FsError> {
        let mut size = 4 + 8 + 12; // revision, CRC, a tail
        for id in begin..end {
            if let Some((t, _)) = self.get(m, tag::mk(0x700, 0x3ff, 0), tag::mk(tag::NAME, id, 0))? {
                size += 4 + tag::size(t);
            }
            if let Some((t, _)) = self.get(m, tag::mk(0x700, 0x3ff, 0), tag::mk(tag::STRUCT, id, 0))? {
                size += 4 + tag::size(t);
            }
        }
        Ok(size)
    }

    /// Rewrite `m` into its sibling block so `extra` more bytes fit.
    /// When even that would not fit and the log holds more than one
    /// entry, the upper half moves to a new pair first, linked by a
    /// hard tail; returns that pair's log, whose ids start at `mid`.
    fn compact(&mut self, m: &mut Mdir, extra: u32) -> Result<Option<(u32, Mdir)>, FsError> {
        let size = self.live_size(m, 0, m.count)?;
        let mut second = None;
        let mut end = m.count;
        if size + extra > self.block_size && m.count > 1 {
            let mid = m.count / 2;
            let pair = [self.alloc()?, self.alloc()?];
            let mut s = self.write_fresh(pair[0], 0, Some(m), mid, m.count, m.tail, m.split)?;
            self.erase(pair[1])?;
            s.pair[1] = pair[1];
            second = Some((mid, s));
            end = mid;
        }
        let (tail, split) = match &second {
            Some((_, s)) => (s.pair, true),
            None => (m.tail, m.split),
        };
        let target = m.pair[1];
        let mut n = self.write_fresh(target, m.rev.wrapping_add(1), Some(m), 0, end, tail, split)?;
        n.pair[1] = m.pair[0];
        *m = n;
        if m.off + extra > self.block_size {
            return Err(FsError::Full);
        }
        Ok(second)
    }

    /// Commit `attrs` (all about one id, or none) to `m`, compacting
    /// and splitting as needed; `m` is updated to the log the attrs
    /// landed in, which may be a new pair with the id shifted.
    pub(crate) fn commit(&mut self, m: &mut Mdir, attrs: &[Attr]) -> Result<(), FsError> {
        if self.append(m, attrs).is_ok() {
            return Ok(());
        }
        let extra = Self::attrs_size(attrs);
        if let Some((mid, mut second)) = self.compact(m, extra)? {
            let id = attrs.iter().map(|a| tag::id(a.tag)).find(|i| *i < 0x3ff).unwrap_or(0x3ff);
            if id != 0x3ff && id >= mid {
                let mut shifted = [Attr::new(0, Src::Bytes(&[])); 8];
                if attrs.len() > shifted.len() {
                    return Err(FsError::Unsupported("too many attributes"));
                }
                for (s, a) in shifted.iter_mut().zip(attrs) {
                    *s = Attr::new(tag::mk(tag::typ(a.tag), tag::id(a.tag) - mid, tag::size(a.tag)), a.src);
                }
                self.append(&mut second, &shifted[..attrs.len()])?;
                *m = second;
                return Ok(());
            }
        }
        self.append(m, attrs)
    }

    /// An empty root log in block 0 (formatting).
    pub(crate) fn write_fresh_root(&mut self) -> Result<Mdir, FsError> {
        let mut m = self.write_fresh(0, 0, None, 0, 0, [BLOCK_NULL; 2], false)?;
        m.pair[1] = 1;
        Ok(m)
    }

    /// The last log of the directory chain starting at `pair`: where
    /// new entries go.
    fn last_of(&mut self, pair: [u32; 2]) -> Result<Mdir, FsError> {
        let mut m = self.fetch(pair)?;
        let mut hops = 0;
        while m.split {
            hops += 1;
            if hops > self.block_count {
                return Err(FsError::Corrupt);
            }
            m = self.fetch(m.tail)?;
        }
        Ok(m)
    }

    // ---- entries ----------------------------------------------------------------

    fn delete_entry(&mut self, m: &mut Mdir, id: u32) -> Result<(), FsError> {
        self.commit(m, &[Attr::new(tag::mk(tag::DELETE, id, 0), Src::Bytes(&[]))])
    }

    fn free_data(&mut self, data: Data) -> Result<(), FsError> {
        if let Data::Ctz { head, size } = data {
            if size == 0 {
                return Ok(());
            }
            let (mut index, _) = self.ctz_index(size - 1);
            let mut block = head;
            loop {
                self.mark(block, false);
                if index == 0 {
                    return Ok(());
                }
                let mut b = [0u8; 4];
                self.read(block, 0, &mut b)?;
                block = crate::u32le(&b);
                index -= 1;
            }
        }
        Ok(())
    }

    /// Add an entry to the directory at `dir`: create, name, struct.
    fn add_entry(&mut self, dir: [u32; 2], name: &str, kind: u32, st: Attr) -> Result<(), FsError> {
        if name.len() > self.name_max as usize || name.len() > 0x3fe {
            return Err(FsError::Unsupported("name too long"));
        }
        let mut m = self.last_of(dir)?;
        let id = m.count;
        let attrs = [
            Attr::new(tag::mk(tag::CREATE, id, 0), Src::Bytes(&[])),
            Attr::new(tag::mk(kind, id, name.len() as u32), Src::Bytes(name.as_bytes())),
            Attr::new(tag::mk(tag::typ(st.tag), id, tag::size(st.tag)), st.src),
        ];
        self.commit(&mut m, &attrs)
    }

    // ---- the public operations ------------------------------------------------

    /// Start a new file at `path`; an existing file there is replaced.
    pub fn create(&mut self, path: &str) -> Result<FileWriter, FsError> {
        let (dir, base) = self.resolve_parent(path)?;
        if let Some(old) = self.find_in(dir, base)? {
            if old.is_dir {
                return Err(FsError::IsADirectory);
            }
            let mut m = old.m;
            self.delete_entry(&mut m, old.id)?;
            self.free_data(old.data)?;
        }
        self.add_entry(dir, base, tag::REG, Attr::new(tag::mk(tag::INLINESTRUCT, 0, 0), Src::Bytes(&[])))?;
        let mut w = FileWriter {
            dir,
            name: [0; NAME_MAX],
            name_len: base.len().min(NAME_MAX),
            head: BLOCK_NULL,
            index: 0,
            block: BLOCK_NULL,
            off: 0,
            written: 0,
            buf: [0; 256],
            buf_len: 0,
        };
        w.name[..w.name_len].copy_from_slice(&base.as_bytes()[..w.name_len]);
        Ok(w)
    }

    pub fn remove(&mut self, path: &str) -> Result<(), FsError> {
        let (dir, base) = self.resolve_parent(path)?;
        let f = self.find_in(dir, base)?.ok_or(FsError::NotFound)?;
        if f.is_dir {
            return Err(FsError::IsADirectory);
        }
        let mut m = f.m;
        self.delete_entry(&mut m, f.id)?;
        self.free_data(f.data)
    }

    pub fn mkdir(&mut self, path: &str) -> Result<(), FsError> {
        let (dir, base) = self.resolve_parent(path)?;
        if self.find_in(dir, base)?.is_some() {
            return Err(FsError::Unsupported("already exists"));
        }
        let mut last = self.last_of(dir)?;
        // The new directory takes the parent's place in the list after
        // the parent; its own log starts empty with that tail.
        let pair = [self.alloc()?, self.alloc()?];
        self.write_fresh(pair[0], 0, None, 0, 0, last.tail, false)?;
        self.erase(pair[1])?;
        let mut pb = [0u8; 8];
        pb[0..4].copy_from_slice(&pair[0].to_le_bytes());
        pb[4..8].copy_from_slice(&pair[1].to_le_bytes());
        let id = last.count;
        let attrs = [
            Attr::new(tag::mk(tag::CREATE, id, 0), Src::Bytes(&[])),
            Attr::new(tag::mk(tag::DIR, id, base.len() as u32), Src::Bytes(base.as_bytes())),
            Attr::new(tag::mk(tag::DIRSTRUCT, id, 8), Src::Bytes(&pb)),
            Attr::new(tag::mk(tag::SOFTTAIL, 0x3ff, 8), Src::Bytes(&pb)),
        ];
        self.commit(&mut last, &attrs)
    }

    pub fn rmdir(&mut self, path: &str) -> Result<(), FsError> {
        let (dir, base) = self.resolve_parent(path)?;
        let f = self.find_in(dir, base)?.ok_or(FsError::NotFound)?;
        if !f.is_dir {
            return Err(FsError::NotADirectory);
        }
        let mut occupied = false;
        self.walk_dir(f.pair, |_, _, _, _| {
            occupied = true;
            Ok(false)
        })?;
        if occupied {
            return Err(FsError::NotEmpty);
        }
        // Unlink from the directory list: whoever's tail names this
        // pair adopts its tail. Then drop the entry, then the blocks.
        let victim_last = self.last_of(f.pair)?;
        let mut cur = self.fetch([0, 1])?;
        let mut hops = 0;
        loop {
            if cur.tail == f.pair {
                break;
            }
            hops += 1;
            if hops > self.block_count || cur.tail[0] == BLOCK_NULL {
                return Err(FsError::Corrupt);
            }
            cur = self.fetch(cur.tail)?;
        }
        let mut tb = [0u8; 8];
        tb[0..4].copy_from_slice(&victim_last.tail[0].to_le_bytes());
        tb[4..8].copy_from_slice(&victim_last.tail[1].to_le_bytes());
        let t = tag::mk(if cur.split { tag::HARDTAIL } else { tag::SOFTTAIL }, 0x3ff, 8);
        self.commit(&mut cur, &[Attr::new(t, Src::Bytes(&tb))])?;
        // The predecessor is usually the parent itself, so look the
        // entry up again in the log as it now stands.
        let f = self.find_in(dir, base)?.ok_or(FsError::Corrupt)?;
        let mut m = f.m;
        self.delete_entry(&mut m, f.id)?;
        // Every pair of the removed directory's chain.
        let mut p = f.pair;
        loop {
            let pm = self.fetch(p)?;
            self.mark(pm.pair[0], false);
            self.mark(pm.pair[1], false);
            if !pm.split {
                break;
            }
            p = pm.tail;
        }
        Ok(())
    }

    /// Rename or move within the volume. Two commits (the new entry,
    /// then the old one deleted), not the reference's atomic move.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        let (fdir, fbase) = self.resolve_parent(from)?;
        let src = self.find_in(fdir, fbase)?.ok_or(FsError::NotFound)?;
        let (ddir, dbase) = match self.resolve(to) {
            Ok(Located::Dir(d)) if !(src.is_dir && d == src.pair) => (d, fbase),
            _ => self.resolve_parent(to)?,
        };
        if ddir == fdir && dbase == fbase {
            return Ok(());
        }
        if let Some(dst) = self.find_in(ddir, dbase)? {
            if dst.is_dir {
                return Err(FsError::IsADirectory);
            }
            let mut m = dst.m;
            self.delete_entry(&mut m, dst.id)?;
            self.free_data(dst.data)?;
        }
        // Re-find the source: the destination's directory may be the
        // same log and the delete above shifted ids.
        let src = self.find_in(fdir, fbase)?.ok_or(FsError::Corrupt)?;
        let st = self.struct_attr(&src)?;
        let kind = if src.is_dir { tag::DIR } else { tag::REG };
        self.add_entry(ddir, dbase, kind, st)?;
        let src = self.find_in(fdir, fbase)?.ok_or(FsError::Corrupt)?;
        let mut m = src.m;
        self.delete_entry(&mut m, src.id)
    }

    /// The struct tag of a found entry, as an attribute copying from
    /// where it lies.
    fn struct_attr(&mut self, f: &Found) -> Result<Attr<'static>, FsError> {
        let (t, off) = self
            .get(&f.m, tag::mk(0x700, 0x3ff, 0), tag::mk(tag::STRUCT, f.id, 0))?
            .ok_or(FsError::Corrupt)?;
        Ok(Attr::new(t, Src::Block { block: f.m.pair[0], off, len: tag::size(t) }))
    }

    /// Write a whole file in one call.
    pub fn write_all(&mut self, path: &str, data: &[u8]) -> Result<u32, FsError> {
        let mut w = self.create(path)?;
        w.write(self, data)?;
        w.finish(self)
    }

    /// Copy a file within this volume.
    pub fn copy(&mut self, from: &str, to: &str) -> Result<u32, FsError> {
        let src = match self.resolve(from)? {
            Located::Dir(_) => return Err(FsError::IsADirectory),
            Located::File(f) => f,
        };
        let mut w = self.create(to)?;
        let mut buf = [0u8; 256];
        match src.data {
            Data::Inline { block, off, size } => {
                let mut pos = 0;
                while pos < size {
                    let n = (size - pos).min(256) as usize;
                    self.read(block, off + pos, &mut buf[..n])?;
                    w.write(self, &buf[..n])?;
                    pos += n as u32;
                }
            }
            Data::Ctz { head, size } => {
                if size > 0 {
                    let (last, _) = self.ctz_index(size - 1);
                    let mut pos = 0;
                    while pos < size {
                        let (index, off) = self.ctz_index(pos);
                        let block = self.ctz_find(head, last, index)?;
                        let n = (self.block_size - off).min(size - pos).min(256) as usize;
                        self.read(block, off, &mut buf[..n])?;
                        w.write(self, &buf[..n])?;
                        pos += n as u32;
                    }
                }
            }
        }
        w.finish(self)
    }

}

/// A file being written: data buffered 256 bytes at a time into a
/// skip list once it outgrows the inline limit; the entry is patched
/// in `finish`.
pub struct FileWriter {
    dir: [u32; 2],
    name: [u8; NAME_MAX],
    name_len: usize,
    /// Skip list so far: the last block written and its index.
    head: u32,
    index: u32,
    /// The block being filled and the offset within it.
    block: u32,
    off: u32,
    written: u32,
    buf: [u8; 256],
    buf_len: usize,
}

impl FileWriter {
    pub fn write<F: Flash>(&mut self, vol: &mut Volume<F>, mut data: &[u8]) -> Result<(), FsError> {
        while !data.is_empty() {
            let take = data.len().min(256 - self.buf_len);
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 256 {
                self.flush(vol)?;
            }
        }
        Ok(())
    }

    /// Move the buffer into the skip list, opening blocks as needed.
    fn flush<F: Flash>(&mut self, vol: &mut Volume<F>) -> Result<(), FsError> {
        let mut src = 0usize;
        while src < self.buf_len {
            if self.block == BLOCK_NULL || self.off == vol.block_size {
                self.extend(vol)?;
            }
            let n = ((vol.block_size - self.off) as usize).min(self.buf_len - src);
            vol.program(self.block, self.off, &self.buf[src..src + n])?;
            self.off += n as u32;
            self.written += n as u32;
            src += n;
        }
        self.buf_len = 0;
        Ok(())
    }

    /// Open the next block of the skip list: its pointers to blocks
    /// 1, 2, 4, ... back, read from the previous block's own pointers.
    fn extend<F: Flash>(&mut self, vol: &mut Volume<F>) -> Result<(), FsError> {
        let nblock = vol.alloc()?;
        vol.erase(nblock)?;
        if self.block == BLOCK_NULL {
            self.block = nblock;
            self.head = nblock;
            self.index = 0;
            self.off = 0;
            return Ok(());
        }
        let index = self.index + 1;
        let skips = index.trailing_zeros() + 1;
        let mut nhead = self.block;
        for i in 0..skips {
            vol.program(nblock, 4 * i, &nhead.to_le_bytes())?;
            if i != skips - 1 {
                let mut b = [0u8; 4];
                vol.read(nhead, 4 * i, &mut b)?;
                nhead = crate::u32le(&b);
            }
        }
        self.block = nblock;
        self.head = nblock;
        self.index = index;
        self.off = 4 * skips;
        Ok(())
    }

    /// Publish the file: inline when small, else its skip list.
    pub fn finish<F: Flash>(mut self, vol: &mut Volume<F>) -> Result<u32, FsError> {
        let total = self.written + self.buf_len as u32;
        let name_buf = self.name;
        let name = core::str::from_utf8(&name_buf[..self.name_len]).map_err(|_| FsError::Corrupt)?;
        let attr_inline;
        let attr_ctz;
        let mut hs = [0u8; 8];
        let st = if self.block == BLOCK_NULL && total <= INLINE_MAX {
            attr_inline = Attr::new(tag::mk(tag::INLINESTRUCT, 0, total), Src::Bytes(&self.buf[..self.buf_len]));
            attr_inline
        } else {
            self.flush(vol)?;
            hs[0..4].copy_from_slice(&self.head.to_le_bytes());
            hs[4..8].copy_from_slice(&self.written.to_le_bytes());
            attr_ctz = Attr::new(tag::mk(tag::CTZSTRUCT, 0, 8), Src::Bytes(&hs));
            attr_ctz
        };
        let f = vol.find_in(self.dir, name)?.ok_or(FsError::NotFound)?;
        let mut m = f.m;
        let a = Attr::new(tag::mk(tag::typ(st.tag), f.id, tag::size(st.tag)), st.src);
        vol.commit(&mut m, &[a])?;
        Ok(total)
    }
}
