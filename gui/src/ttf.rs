//! TrueType font parsing: enough of the format to turn a codepoint
//! into scaled line segments and an advance width. Quadratic outlines
//! only (real TrueType `glyf` data, which is what IBM Plex Sans
//! ships); no hinting, no CFF, no GPOS kerning.
//!
//! The font lives wherever the caller keeps it (flash via
//! `include_bytes!`, a file loaded into RAM); this module only borrows
//! the bytes and validates every offset against the slice, so a
//! truncated or hostile font returns `None` instead of a fault.

const MAX_PTS: usize = 256;

/// One composite-depth level of outline decode buffers. TrueType
/// coordinates are i16 by definition, so they stay i16 here.
pub struct OutlineLevel {
    flags: [u8; MAX_PTS],
    xs: [i16; MAX_PTS],
    ys: [i16; MAX_PTS],
}

/// Decode workspace for [`Font::for_each_line`]: about 3.8 KB that
/// would otherwise land on the caller's stack once per composite
/// level. Three levels cover any sane font (Plex needs two).
pub struct OutlineScratch {
    levels: [OutlineLevel; 3],
}

impl OutlineScratch {
    pub const fn new() -> OutlineScratch {
        OutlineScratch {
            levels: [
                OutlineLevel { flags: [0; MAX_PTS], xs: [0; MAX_PTS], ys: [0; MAX_PTS] },
                OutlineLevel { flags: [0; MAX_PTS], xs: [0; MAX_PTS], ys: [0; MAX_PTS] },
                OutlineLevel { flags: [0; MAX_PTS], xs: [0; MAX_PTS], ys: [0; MAX_PTS] },
            ],
        }
    }
}

impl Default for OutlineScratch {
    fn default() -> Self {
        Self::new()
    }
}

/// A parsed font: table offsets resolved, ready to answer questions.
#[derive(Clone, Copy)]
pub struct Font<'a> {
    data: &'a [u8],
    glyf: usize,
    loca: usize,
    /// Offset of the selected cmap subtable (format 4 or 12).
    cmap_sub: usize,
    hmtx: usize,
    pub units_per_em: u16,
    loca_long: bool,
    num_glyphs: u16,
    num_hmetrics: u16,
    pub ascender: i16,
    pub descender: i16,
}

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*d.get(o)?, *d.get(o + 1)?]))
}

fn i16_at(d: &[u8], o: usize) -> Option<i16> {
    u16_at(d, o).map(|v| v as i16)
}

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *d.get(o)?,
        *d.get(o + 1)?,
        *d.get(o + 2)?,
        *d.get(o + 3)?,
    ]))
}

impl<'a> Font<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Font<'a>> {
        // sfnt header: version, table count, then 16-byte records.
        if u32_at(data, 0)? != 0x0001_0000 {
            return None; // CFF ('OTTO') and collections are not handled
        }
        let n = u16_at(data, 4)? as usize;
        let find = |tag: &[u8; 4]| -> Option<usize> {
            for i in 0..n {
                let rec = 12 + i * 16;
                if data.get(rec..rec + 4)? == tag {
                    return Some(u32_at(data, rec + 8)? as usize);
                }
            }
            None
        };
        let head = find(b"head")?;
        let maxp = find(b"maxp")?;
        let hhea = find(b"hhea")?;
        let cmap = find(b"cmap")?;
        let loca = find(b"loca")?;
        let glyf = find(b"glyf")?;
        let hmtx = find(b"hmtx")?;

        // cmap: prefer a Windows BMP (3,1) format-4 subtable, else a
        // full-repertoire (3,10) format 12.
        let mut cmap_sub = None;
        for i in 0..u16_at(data, cmap + 2)? as usize {
            let rec = cmap + 4 + i * 8;
            let platform = u16_at(data, rec)?;
            let encoding = u16_at(data, rec + 2)?;
            let off = cmap + u32_at(data, rec + 4)? as usize;
            let format = u16_at(data, off)?;
            match (platform, encoding, format) {
                (3, 1, 4) => cmap_sub = Some(off),
                (3, 10, 12) if cmap_sub.is_none() => cmap_sub = Some(off),
                (0, _, 4) if cmap_sub.is_none() => cmap_sub = Some(off),
                _ => {}
            }
        }

        Some(Font {
            data,
            glyf,
            loca,
            cmap_sub: cmap_sub?,
            hmtx,
            units_per_em: u16_at(data, head + 18)?,
            loca_long: i16_at(data, head + 50)? != 0,
            num_glyphs: u16_at(data, maxp + 4)?,
            num_hmetrics: u16_at(data, hhea + 34)?,
            ascender: i16_at(data, hhea + 4)?,
            descender: i16_at(data, hhea + 6)?,
        })
    }

    /// Codepoint to glyph id (0 = .notdef).
    pub fn glyph_index(&self, c: char) -> u16 {
        let d = self.data;
        let s = self.cmap_sub;
        let cp = c as u32;
        match u16_at(d, s) {
            Some(4) => {
                if cp > 0xFFFF {
                    return 0;
                }
                let segx2 = match u16_at(d, s + 6) {
                    Some(v) => v as usize,
                    None => return 0,
                };
                let ends = s + 14;
                let starts = ends + segx2 + 2;
                let deltas = starts + segx2;
                let ranges = deltas + segx2;
                for seg in (0..segx2).step_by(2) {
                    let end = u16_at(d, ends + seg).unwrap_or(0) as u32;
                    if cp <= end {
                        let start = u16_at(d, starts + seg).unwrap_or(0xFFFF) as u32;
                        if cp < start {
                            return 0;
                        }
                        let delta = u16_at(d, deltas + seg).unwrap_or(0);
                        let ro = u16_at(d, ranges + seg).unwrap_or(0) as usize;
                        if ro == 0 {
                            return (cp as u16).wrapping_add(delta);
                        }
                        let idx = ranges + seg + ro + (cp - start) as usize * 2;
                        let g = u16_at(d, idx).unwrap_or(0);
                        return if g == 0 { 0 } else { g.wrapping_add(delta) };
                    }
                }
                0
            }
            Some(12) => {
                let n = u32_at(d, s + 12).unwrap_or(0) as usize;
                for i in 0..n {
                    let g = s + 16 + i * 12;
                    let start = u32_at(d, g).unwrap_or(u32::MAX);
                    let end = u32_at(d, g + 4).unwrap_or(0);
                    if cp >= start && cp <= end {
                        let base = u32_at(d, g + 8).unwrap_or(0);
                        return (base + (cp - start)) as u16;
                    }
                }
                0
            }
            _ => 0,
        }
    }

    /// Advance width in font units.
    pub fn advance(&self, glyph: u16) -> u16 {
        let i = glyph.min(self.num_hmetrics.saturating_sub(1)) as usize;
        u16_at(self.data, self.hmtx + i * 4).unwrap_or(0)
    }

    fn glyph_range(&self, glyph: u16) -> Option<(usize, usize)> {
        if glyph >= self.num_glyphs {
            return None;
        }
        let i = glyph as usize;
        let (a, b) = if self.loca_long {
            (
                u32_at(self.data, self.loca + i * 4)? as usize,
                u32_at(self.data, self.loca + i * 4 + 4)? as usize,
            )
        } else {
            (
                u16_at(self.data, self.loca + i * 2)? as usize * 2,
                u16_at(self.data, self.loca + i * 2 + 2)? as usize * 2,
            )
        };
        (b > a).then_some((self.glyf + a, self.glyf + b))
    }

    /// The glyph's bounding box in font units, `None` for empty glyphs
    /// (space renders nothing and that is correct).
    pub fn bbox(&self, glyph: u16) -> Option<(i16, i16, i16, i16)> {
        let (o, _) = self.glyph_range(glyph)?;
        Some((
            i16_at(self.data, o + 2)?,
            i16_at(self.data, o + 4)?,
            i16_at(self.data, o + 6)?,
            i16_at(self.data, o + 8)?,
        ))
    }

    /// Walk the outline as line segments in font units, transformed by
    /// `(sx, sy, dx, dy)` (scale then offset), quadratics flattened.
    /// Composite glyphs recurse one scratch level per component depth;
    /// unsupported exotica is skipped rather than failing the glyph.
    ///
    /// The point buffers live in `scratch`, NOT on the stack: 2.5 KB
    /// per level is more than an embedded task stack wants to donate,
    /// and the first version doing so was found by an MPU stack guard.
    pub fn for_each_line(
        &self,
        glyph: u16,
        sx: f32,
        sy: f32,
        dx: f32,
        dy: f32,
        scratch: &mut OutlineScratch,
        sink: &mut impl FnMut(f32, f32, f32, f32),
    ) {
        self.outline(glyph, sx, sy, dx, dy, &mut scratch.levels, sink);
    }

    fn outline(
        &self,
        glyph: u16,
        sx: f32,
        sy: f32,
        dx: f32,
        dy: f32,
        scratch: &mut [OutlineLevel],
        sink: &mut impl FnMut(f32, f32, f32, f32),
    ) {
        // One scratch level per composite depth; running out means a
        // pathological font, and the component is skipped.
        let Some((lvl, deeper)) = scratch.split_first_mut() else {
            return;
        };
        let Some((o, end)) = self.glyph_range(glyph) else {
            return;
        };
        let d = self.data;
        let Some(ncont) = i16_at(d, o) else { return };

        if ncont < 0 {
            // Composite: components with an offset, optionally scaled.
            let mut p = o + 10;
            loop {
                let Some(flags) = u16_at(d, p) else { return };
                let Some(gi) = u16_at(d, p + 2) else { return };
                p += 4;
                let words = flags & 0x0001 != 0;
                let (a1, a2) = if words {
                    let a = i16_at(d, p).unwrap_or(0) as f32;
                    let b = i16_at(d, p + 2).unwrap_or(0) as f32;
                    p += 4;
                    (a, b)
                } else {
                    let a = *d.get(p).unwrap_or(&0) as i8 as f32;
                    let b = *d.get(p + 1).unwrap_or(&0) as i8 as f32;
                    p += 2;
                    (a, b)
                };
                let (mut csx, mut csy) = (1.0f32, 1.0f32);
                if flags & 0x0008 != 0 {
                    let s = i16_at(d, p).unwrap_or(0) as f32 / 16384.0;
                    csx = s;
                    csy = s;
                    p += 2;
                } else if flags & 0x0040 != 0 {
                    csx = i16_at(d, p).unwrap_or(0) as f32 / 16384.0;
                    csy = i16_at(d, p + 2).unwrap_or(0) as f32 / 16384.0;
                    p += 4;
                } else if flags & 0x0080 != 0 {
                    p += 8; // 2x2 matrix: rare, skip the component
                    if flags & 0x0020 == 0 {
                        return;
                    }
                    continue;
                }
                if flags & 0x0002 != 0 {
                    // args are x/y offsets in font units
                    self.outline(
                        gi,
                        sx * csx,
                        sy * csy,
                        dx + a1 * sx,
                        dy + a2 * sy,
                        deeper,
                        sink,
                    );
                }
                if flags & 0x0020 == 0 {
                    return;
                }
            }
        }

        // Simple glyph: decode the point arrays into this scratch level.
        let ncont = ncont as usize;
        let mut ends = [0u16; 32];
        if ncont > ends.len() {
            return; // Plex tops out far below this
        }
        for (i, e) in ends.iter_mut().take(ncont).enumerate() {
            *e = u16_at(d, o + 10 + i * 2).unwrap_or(0);
        }
        let npts = ends[ncont - 1] as usize + 1;
        if npts > MAX_PTS {
            return;
        }
        let ins = u16_at(d, o + 10 + ncont * 2).unwrap_or(0) as usize;
        let mut p = o + 12 + ncont * 2 + ins;

        // Flags, run-length encoded.
        let flags = &mut lvl.flags;
        let mut i = 0;
        while i < npts {
            let f = *d.get(p).unwrap_or(&0);
            p += 1;
            flags[i] = f;
            i += 1;
            if f & 0x08 != 0 {
                let mut rep = *d.get(p).unwrap_or(&0);
                p += 1;
                while rep > 0 && i < npts {
                    flags[i] = f;
                    i += 1;
                    rep -= 1;
                }
            }
        }
        if p > end {
            return;
        }

        // Coordinates: deltas, short-or-skip encoding, x then y. They
        // are i16 in the format, so they stay i16 in the scratch.
        let xs = &mut lvl.xs;
        let ys = &mut lvl.ys;
        let mut acc = 0i32;
        for i in 0..npts {
            let f = flags[i];
            if f & 0x02 != 0 {
                let v = *d.get(p).unwrap_or(&0) as i32;
                p += 1;
                acc += if f & 0x10 != 0 { v } else { -v };
            } else if f & 0x10 == 0 {
                acc += i16_at(d, p).unwrap_or(0) as i32;
                p += 2;
            }
            xs[i] = acc as i16;
        }
        acc = 0;
        for i in 0..npts {
            let f = flags[i];
            if f & 0x04 != 0 {
                let v = *d.get(p).unwrap_or(&0) as i32;
                p += 1;
                acc += if f & 0x20 != 0 { v } else { -v };
            } else if f & 0x20 == 0 {
                acc += i16_at(d, p).unwrap_or(0) as i32;
                p += 2;
            }
            ys[i] = acc as i16;
        }

        // Contours to segments. TrueType: consecutive off-curve points
        // imply an on-curve midpoint between them.
        let tx = |x: f32, y: f32| (x * sx + dx, y * sy + dy);
        let mut start = 0usize;
        for c in 0..ncont {
            let e = ends[c] as usize;
            let n = e + 1 - start;
            if n < 2 {
                start = e + 1;
                continue;
            }
            let on = |i: usize| flags[start + i % n] & 0x01 != 0;
            let pt = |i: usize| {
                (
                    xs[start + i % n] as f32,
                    ys[start + i % n] as f32,
                )
            };
            let mid = |a: (f32, f32), b: (f32, f32)| ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);

            // Find a starting on-curve point (or synthesize one).
            let mut first = None;
            for i in 0..n {
                if on(i) {
                    first = Some(i);
                    break;
                }
            }
            let (mut cur, ifirst) = match first {
                Some(i) => (pt(i), i),
                None => (mid(pt(0), pt(1)), 0), // all off-curve: rare
            };
            let anchor = cur;
            let mut i = ifirst + 1;
            let stop = ifirst + n;
            while i <= stop {
                if on(i) {
                    let p1 = pt(i);
                    let (a, b) = tx(cur.0, cur.1);
                    let (c2, d2) = tx(p1.0, p1.1);
                    sink(a, b, c2, d2);
                    cur = p1;
                    i += 1;
                } else {
                    let ctrl = pt(i);
                    let nxt = if on(i + 1) { pt(i + 1) } else { mid(ctrl, pt(i + 1)) };
                    // Flatten the quadratic in 8 steps: invisible at
                    // UI sizes, and the rasterizer sees only lines.
                    let mut prev = cur;
                    for step in 1..=8 {
                        let t = step as f32 / 8.0;
                        let omt = 1.0 - t;
                        let qx = omt * omt * cur.0 + 2.0 * omt * t * ctrl.0 + t * t * nxt.0;
                        let qy = omt * omt * cur.1 + 2.0 * omt * t * ctrl.1 + t * t * nxt.1;
                        let (a, b) = tx(prev.0, prev.1);
                        let (c2, d2) = tx(qx, qy);
                        sink(a, b, c2, d2);
                        prev = (qx, qy);
                    }
                    cur = nxt;
                    i += 1;
                }
            }
            // Close the contour.
            let (a, b) = tx(cur.0, cur.1);
            let (c2, d2) = tx(anchor.0, anchor.1);
            sink(a, b, c2, d2);
            start = e + 1;
        }
    }
}
