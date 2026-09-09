//! Mounting, log fetching and walking, path lookup, file reading.

use core::cmp::Ordering;

use thyra_hal::Flash;

use crate::{crc32, newer, tag, u32le, Buffers, Entry, FsError, Mdir, Volume, BLOCK_NULL, CACHE, MAX_BLOCKS, NAME_MAX};

/// Where a file's bytes are.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Data {
    /// `size` bytes at `off` in metadata block `block`.
    Inline { block: u32, off: u32, size: u32 },
    /// A skip list ending at `head`.
    Ctz { head: u32, size: u32 },
}

pub(crate) struct Found {
    pub m: Mdir,
    pub id: u32,
    pub is_dir: bool,
    pub data: Data,
    /// A directory's own pair.
    pub pair: [u32; 2],
}

pub(crate) enum Located {
    Dir([u32; 2]),
    File(Found),
}

impl<F: Flash> Volume<F> {
    /// Mount: the superblock lives in the root pair, blocks 0 and 1.
    pub fn mount(dev: F, bufs: &'static Buffers) -> Result<Volume<F>, FsError> {
        let mut v = Volume {
            block_size: dev.block_size(),
            block_count: dev.block_count().min(MAX_BLOCKS),
            name_max: 255,
            bufs,
            cursor: 0,
            cache_block: BLOCK_NULL,
            cache_off: 0,
            dev,
        };
        // A root pair with no valid commit in either block is not a
        // corrupt littlefs, it is no littlefs at all (a FAT-formatted
        // NOR, an erased one), and the caller may then try the block
        // view; corruption deeper in the tree stays Corrupt.
        let root = v.fetch([0, 1]).map_err(|e| match e {
            FsError::Corrupt => FsError::NoFilesystem,
            e => e,
        })?;
        // The superblock entry: name "littlefs" at id 0, then its struct.
        let mut name = [0u8; 8];
        let (_, off) = v
            .get(&root, tag::mk(0x7ff, 0x3ff, 0), tag::mk(tag::SUPERBLOCK, 0, 8))?
            .ok_or(FsError::NoFilesystem)?;
        v.read(root.pair[0], off, &mut name)?;
        if &name != b"littlefs" {
            return Err(FsError::NoFilesystem);
        }
        let mut sb = [0u8; 24];
        let (t, off) = v
            .get(&root, tag::mk(0x7ff, 0x3ff, 0), tag::mk(tag::INLINESTRUCT, 0, 24))?
            .ok_or(FsError::NoFilesystem)?;
        if tag::size(t) < 24 {
            return Err(FsError::NoFilesystem);
        }
        v.read(root.pair[0], off, &mut sb)?;
        let version = u32le(&sb[0..]);
        if version >> 16 != 2 {
            return Err(FsError::Unsupported("littlefs major version"));
        }
        let block_size = u32le(&sb[4..]);
        let block_count = u32le(&sb[8..]);
        if block_size != v.block_size || block_count == 0 || block_count > v.dev.block_count() {
            return Err(FsError::Unsupported("littlefs geometry differs from the device"));
        }
        if block_count > MAX_BLOCKS {
            return Err(FsError::Unsupported("littlefs volume over 8192 blocks"));
        }
        v.block_count = block_count;
        v.name_max = u32le(&sb[12..]).max(1);
        v.rebuild_used()?;
        Ok(v)
    }

    pub(crate) fn read(&mut self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), FsError> {
        if block >= self.block_count || off as u64 + buf.len() as u64 > self.block_size as u64 {
            return Err(FsError::Corrupt);
        }
        let wstart = off - off % CACHE as u32;
        let wlen = (self.block_size - wstart).min(CACHE as u32);
        if buf.len() >= 256 || off + buf.len() as u32 > wstart + wlen {
            // File data comes in whole chunks and would only evict the
            // log or skip-list block a walk is using; it goes straight
            // to the device, as does the rare window-crossing read.
            self.dev.read(block, off, buf)?;
            return Ok(());
        }
        if self.cache_block != block || self.cache_off != wstart {
            self.cache_block = BLOCK_NULL;
            let bufs = self.bufs;
            // SAFETY: see `Buffers`; the device read borrows nothing of `self` but `dev`.
            let cache = unsafe { &mut *bufs.cache.get() };
            self.dev.read(block, wstart, &mut cache[..wlen as usize])?;
            self.cache_block = block;
            self.cache_off = wstart;
        }
        let start = (off - wstart) as usize;
        buf.copy_from_slice(&self.cache()[start..start + buf.len()]);
        Ok(())
    }

    fn read_u32(&mut self, block: u32, off: u32) -> Result<u32, FsError> {
        let mut b = [0u8; 4];
        self.read(block, off, &mut b)?;
        Ok(u32le(&b))
    }

    /// Replay one block's log: its revision, and the state left by the
    /// last commit whose CRC holds. `None` when the block holds no
    /// valid commit at all. When `want` is given, also the name tag of
    /// the entry called that in the same pass, its id carried across
    /// the creates and deletes met after it, so a lookup costs one log
    /// walk rather than one per entry.
    fn parse_match(&mut self, block: u32, want: Option<&[u8]>) -> Result<Option<(Mdir, Option<u32>)>, FsError> {
        if block >= self.block_count {
            return Ok(None);
        }
        let mut raw = [0u8; 4];
        self.read(block, 0, &mut raw)?;
        let rev = u32le(&raw);
        let mut crc = crc32(0xffff_ffff, &raw);
        let mut off = 4u32;
        let mut ptag = 0xffff_ffffu32;
        let mut count = 0i32;
        // The matching name tag so far, as the reference keeps it: -1
        // for none, bit 31 set once it is known deleted or bettered.
        let mut tempbest: i32 = -1;
        let mut best: i32 = -1;
        let mut tail = [BLOCK_NULL; 2];
        let mut split = false;
        let mut result: Option<Mdir> = None;
        let mut chunk = [0u8; 64];
        loop {
            if off + 4 > self.block_size {
                break;
            }
            self.read(block, off, &mut raw)?;
            crc = crc32(crc, &raw);
            let t = u32::from_be_bytes(raw) ^ ptag;
            if !tag::valid(t) {
                break;
            }
            let dsize = tag::dsize(t);
            if off + dsize > self.block_size {
                break;
            }
            ptag = t;
            off += 4;
            if tag::type1(t) == tag::CRC {
                let dcrc = self.read_u32(block, off)?;
                if crc != dcrc {
                    break;
                }
                // The low chunk bit says which way the next tag's valid
                // bit was expected to lie.
                ptag ^= (tag::chunk(t) & 1) << 31;
                crc = 0xffff_ffff;
                off += dsize - 4;
                best = tempbest;
                result = Some(Mdir {
                    pair: [block, BLOCK_NULL],
                    rev,
                    off,
                    etag: ptag,
                    count: count.max(0) as u32,
                    tail,
                    split,
                });
                continue;
            }
            // Data, into the running CRC; a file or directory name is
            // compared with the wanted one on the way past.
            let named = matches!(tag::typ(t), tag::REG | tag::DIR);
            let mut cmp = Ordering::Equal;
            let mut left = dsize - 4;
            let mut doff = off;
            while left > 0 {
                let n = left.min(chunk.len() as u32) as usize;
                self.read(block, doff, &mut chunk[..n])?;
                crc = crc32(crc, &chunk[..n]);
                if let (Some(w), true, Ordering::Equal) = (want, named, cmp) {
                    let at = (doff - off) as usize;
                    let w = w.get(at..).unwrap_or(&[]);
                    let k = n.min(w.len());
                    cmp = chunk[..k].cmp(&w[..k]);
                }
                doff += n as u32;
                left -= n as u32;
            }
            if let (Some(w), true) = (want, named) {
                if cmp == Ordering::Equal {
                    cmp = (dsize - 4).cmp(&(w.len() as u32));
                }
                if cmp == Ordering::Equal {
                    tempbest = t as i32;
                } else if (t & 0x7fff_fc00) == (tempbest as u32 & 0x7fff_fc00) {
                    // The same entry renamed: our match was overwritten.
                    tempbest = -1;
                } else if cmp == Ordering::Greater && tag::id(t) <= tag::id(tempbest as u32) {
                    tempbest = (t | 0x8000_0000) as i32;
                }
            }
            // Ids are positional after a compaction: any tag naming an
            // A name at or past the count extends it; splices shift it.
            if tag::type1(t) == tag::NAME && tag::id(t) < 0x3ff && tag::id(t) as i32 >= count {
                count = tag::id(t) as i32 + 1;
            }
            match tag::type1(t) {
                tag::SPLICE => {
                    count += tag::splice(t);
                    if t == (tag::mk(tag::DELETE, 0, 0) | (tag::mk(0, 0x3ff, 0) & tempbest as u32)) {
                        tempbest = (tempbest as u32 | 0x8000_0000) as i32;
                    } else if tempbest != -1 && tag::id(t) <= tag::id(tempbest as u32) {
                        tempbest = tempbest.wrapping_add(tag::splice(t) << 10);
                    }
                }
                tag::TAIL => {
                    split = tag::chunk(t) & 1 != 0;
                    tail = [self.read_u32(block, off)?, self.read_u32(block, off + 4)?];
                }
                _ => {}
            }
            off += dsize - 4;
        }
        let found = if best >= 0 { Some(best as u32) } else { None };
        Ok(result.map(|m| (m, found)))
    }

    /// Fetch a metadata pair: whichever block carries the newer valid
    /// revision is current.
    pub(crate) fn fetch(&mut self, pair: [u32; 2]) -> Result<Mdir, FsError> {
        Ok(self.fetch_match(pair, None)?.0)
    }

    /// Fetch, and look one name up in the same pass; the name tag
    /// comes back.
    fn fetch_match(&mut self, pair: [u32; 2], want: Option<&[u8]>) -> Result<(Mdir, Option<u32>), FsError> {
        let a = self.parse_match(pair[0], want)?;
        let b = self.parse_match(pair[1], want)?;
        let ((mut m, found), other) = match (a, b) {
            (Some(a), Some(b)) => {
                if newer(b.0.rev, a.0.rev) { (b, pair[0]) } else { (a, pair[1]) }
            }
            (Some(a), None) => (a, pair[1]),
            (None, Some(b)) => (b, pair[0]),
            (None, None) => return Err(FsError::Corrupt),
        };
        m.pair[1] = other;
        Ok((m, found))
    }

    /// The most recent tag in `m` matching `gtag` under `gmask`, with
    /// its data offset in `m.pair[0]`, walking the log backwards and
    /// shifting the wanted id across the creates and deletes met on the
    /// way. `None` when the entry does not exist (or was deleted).
    pub(crate) fn get(&mut self, m: &Mdir, gmask: u32, gtag: u32) -> Result<Option<(u32, u32)>, FsError> {
        let mut off = m.off;
        let mut ntag = m.etag;
        let mut gdiff = 0u32;
        let mut raw = [0u8; 4];
        loop {
            let dsize = tag::dsize(ntag);
            if off < 4 + dsize {
                return Ok(None);
            }
            off -= dsize;
            let t = ntag;
            self.read(m.pair[0], off, &mut raw)?;
            ntag = (u32::from_be_bytes(raw) ^ t) & 0x7fff_ffff;
            if tag::id(gmask) != 0
                && tag::type1(t) == tag::SPLICE
                && tag::id(t) <= tag::id(gtag.wrapping_sub(gdiff))
            {
                if t == (tag::mk(tag::CREATE, 0, 0) | (tag::mk(0, 0x3ff, 0) & gtag.wrapping_sub(gdiff))) {
                    return Ok(None); // this is where the id was created
                }
                // The shift is signed and carries into the type bits on
                // purpose, so subtracting it moves only the id.
                gdiff = gdiff.wrapping_add((tag::splice(t) as u32) << 10);
            }
            if (gmask & t) == (gmask & gtag.wrapping_sub(gdiff)) {
                if tag::is_delete(t) {
                    return Ok(None);
                }
                return Ok(Some((t.wrapping_add(gdiff), off + 4)));
            }
        }
    }

    // ---- directories ----------------------------------------------------------

    /// Name and kind of `id` in `m`, or `None` for an id that is not a
    /// file or directory (the superblock).
    pub(crate) fn name_of(&mut self, m: &Mdir, id: u32, out: &mut [u8; NAME_MAX]) -> Result<Option<(bool, usize)>, FsError> {
        let Some((t, off)) = self.get(m, tag::mk(0x780, 0x3ff, 0), tag::mk(tag::NAME, id, 0))? else {
            return Ok(None);
        };
        let len = tag::size(t) as usize;
        let take = len.min(NAME_MAX);
        self.read(m.pair[0], off, &mut out[..take])?;
        Ok(Some((tag::typ(t) == tag::DIR, take)))
    }

    /// Where `id`'s data or child directory is.
    pub(crate) fn struct_of(&mut self, m: &Mdir, id: u32) -> Result<Option<(Data, [u32; 2])>, FsError> {
        let Some((t, off)) = self.get(m, tag::mk(0x700, 0x3ff, 0), tag::mk(tag::STRUCT, id, 0))? else {
            return Ok(None);
        };
        Ok(Some(match tag::typ(t) {
            tag::INLINESTRUCT => (Data::Inline { block: m.pair[0], off, size: tag::size(t) }, [BLOCK_NULL; 2]),
            tag::CTZSTRUCT => {
                let head = self.read_u32(m.pair[0], off)?;
                let size = self.read_u32(m.pair[0], off + 4)?;
                (Data::Ctz { head, size }, [BLOCK_NULL; 2])
            }
            tag::DIRSTRUCT => {
                let pair = [self.read_u32(m.pair[0], off)?, self.read_u32(m.pair[0], off + 4)?];
                (Data::Inline { block: 0, off: 0, size: 0 }, pair)
            }
            _ => return Ok(None),
        }))
    }

    /// Visit every entry of the directory at `pair`, following hard
    /// tails; `f` returns false to stop.
    pub(crate) fn walk_dir(
        &mut self,
        pair: [u32; 2],
        mut f: impl FnMut(&mut Self, &Mdir, u32, &Entry) -> Result<bool, FsError>,
    ) -> Result<bool, FsError> {
        let mut m = self.fetch(pair)?;
        let mut hops = 0u32;
        loop {
            for id in 0..m.count {
                let mut name = [0u8; NAME_MAX];
                let Some((is_dir, len)) = self.name_of(&m, id, &mut name)? else { continue };
                let size = match self.struct_of(&m, id)? {
                    Some((Data::Inline { size, .. }, _)) if !is_dir => size,
                    Some((Data::Ctz { size, .. }, _)) => size,
                    _ => 0,
                };
                let e = Entry { name, name_len: len, alias: [0; 12], alias_len: 0, is_dir, size };
                if !f(self, &m, id, &e)? {
                    return Ok(true);
                }
            }
            if !m.split {
                return Ok(false);
            }
            hops += 1;
            if hops > self.block_count {
                return Err(FsError::Corrupt);
            }
            m = self.fetch(m.tail)?;
        }
    }

    /// Find `name` in the directory at `pair` (exact match: the format
    /// is case-sensitive).
    pub(crate) fn find_in(&mut self, pair: [u32; 2], name: &str) -> Result<Option<Found>, FsError> {
        let mut p = pair;
        let mut hops = 0u32;
        loop {
            let (m, hit) = self.fetch_match(p, Some(name.as_bytes()))?;
            if let Some(t) = hit {
                let id = tag::id(t);
                let (data, child) = self.struct_of(&m, id)?.ok_or(FsError::Corrupt)?;
                return Ok(Some(Found { m, id, is_dir: tag::typ(t) == tag::DIR, data, pair: child }));
            }
            if !m.split {
                return Ok(None);
            }
            hops += 1;
            if hops > self.block_count {
                return Err(FsError::Corrupt);
            }
            p = m.tail;
        }
    }

    pub(crate) fn resolve(&mut self, path: &str) -> Result<Located, FsError> {
        let mut here = Located::Dir([0, 1]);
        for comp in path.split('/').filter(|c| !c.is_empty() && *c != ".") {
            let pair = match here {
                Located::Dir(p) => p,
                Located::File(_) => return Err(FsError::NotADirectory),
            };
            let f = self.find_in(pair, comp)?.ok_or(FsError::NotFound)?;
            here = if f.is_dir { Located::Dir(f.pair) } else { Located::File(f) };
        }
        Ok(here)
    }

    /// Split "/a/b/name" into the directory pair holding it and "name".
    pub(crate) fn resolve_parent<'a>(&mut self, path: &'a str) -> Result<([u32; 2], &'a str), FsError> {
        let path = path.trim_end_matches('/');
        let (parent, base) = match path.rfind('/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => ("", path),
        };
        if base.is_empty() || base == "." || base == ".." {
            return Err(FsError::NotFound);
        }
        match self.resolve(parent)? {
            Located::Dir(p) => Ok((p, base)),
            Located::File(_) => Err(FsError::NotADirectory),
        }
    }

    /// List a directory, calling `f` for every entry.
    pub fn list(&mut self, path: &str, mut f: impl FnMut(&Entry)) -> Result<(), FsError> {
        let pair = match self.resolve(path)? {
            Located::Dir(p) => p,
            Located::File(_) => return Err(FsError::NotADirectory),
        };
        self.walk_dir(pair, |_, _, _, e| {
            f(e);
            Ok(true)
        })
        .map(|_| ())
    }

    // ---- files -----------------------------------------------------------------

    /// Block index and in-block data offset for byte `off` of a skip
    /// list file: the format's own arithmetic.
    pub(crate) fn ctz_index(&self, off: u32) -> (u32, u32) {
        let b = self.block_size - 2 * 4;
        let mut i = off / b;
        if i == 0 {
            return (0, off);
        }
        i = (off - 4 * ((i - 1).count_ones() + 2)) / b;
        (i, off - b * i - 4 * i.count_ones())
    }

    /// Follow the skip list from `head` (index `current`) down to the
    /// block with index `target`.
    pub(crate) fn ctz_find(&mut self, mut head: u32, mut current: u32, target: u32) -> Result<u32, FsError> {
        while current > target {
            let diff = current - target;
            let skip = ((diff + 1).next_power_of_two().trailing_zeros().saturating_sub(1)).min(current.trailing_zeros());
            head = self.read_u32(head, 4 * skip)?;
            current -= 1 << skip;
        }
        Ok(head)
    }

    /// Stream a file's contents to `f` in chunks; `f` returns false to
    /// stop early. Returns the file's size.
    pub fn read_with(&mut self, path: &str, mut f: impl FnMut(&[u8]) -> bool) -> Result<u32, FsError> {
        let found = match self.resolve(path)? {
            Located::Dir(_) => return Err(FsError::IsADirectory),
            Located::File(fo) => fo,
        };
        let mut buf = [0u8; 256];
        match found.data {
            Data::Inline { block, off, size } => {
                let mut pos = 0;
                while pos < size {
                    let n = (size - pos).min(buf.len() as u32) as usize;
                    self.read(block, off + pos, &mut buf[..n])?;
                    if !f(&buf[..n]) {
                        break;
                    }
                    pos += n as u32;
                }
                Ok(size)
            }
            Data::Ctz { head, size } => {
                if size == 0 {
                    return Ok(0);
                }
                let (last, _) = self.ctz_index(size - 1);
                let mut pos = 0u32;
                while pos < size {
                    let (index, off) = self.ctz_index(pos);
                    let block = self.ctz_find(head, last, index)?;
                    let n = (self.block_size - off).min(size - pos).min(buf.len() as u32) as usize;
                    self.read(block, off, &mut buf[..n])?;
                    if !f(&buf[..n]) {
                        break;
                    }
                    pos += n as u32;
                }
                Ok(size)
            }
        }
    }

    // ---- what is in use --------------------------------------------------------

    /// Walk the whole tree and mark every block it references: every
    /// metadata pair on the directory list, every skip-list block.
    pub(crate) fn rebuild_used(&mut self) -> Result<(), FsError> {
        self.used().fill(0);
        let mut pair = [0u32, 1];
        let mut hops = 0u32;
        loop {
            hops += 1;
            if hops > self.block_count {
                return Err(FsError::Corrupt);
            }
            let m = self.fetch(pair)?;
            self.mark(m.pair[0], true);
            self.mark(m.pair[1], true);
            for id in 0..m.count {
                if let Some((Data::Ctz { head, size }, _)) = self.struct_of(&m, id)? {
                    self.mark_ctz(head, size)?;
                }
            }
            if m.tail[0] == BLOCK_NULL || m.tail[0] >= self.block_count {
                return Ok(());
            }
            pair = m.tail;
        }
    }

    pub(crate) fn mark_ctz(&mut self, head: u32, size: u32) -> Result<(), FsError> {
        if size == 0 {
            return Ok(());
        }
        let (mut index, _) = self.ctz_index(size - 1);
        let mut block = head;
        loop {
            self.mark(block, true);
            if index == 0 {
                return Ok(());
            }
            block = self.read_u32(block, 0)?; // word 0 always points one back
            index -= 1;
        }
    }
}
