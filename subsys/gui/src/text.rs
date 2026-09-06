//! TTF text rendering: exact-coverage rasterization into a glyph
//! cache, alpha-blended onto a [`Surface`].
//!
//! The rasterizer accumulates each outline segment's signed area
//! per pixel and prefix-sums along the row (the accumulation
//! technique font-rs made well known): exact anti-aliased coverage
//! from one pass over the segments, no supersampling.
//!
//! Everything lives in the caller's [`TextRenderer`]: the f32
//! accumulation scratch and a byte arena caching rasterized glyphs by
//! (glyph, size). No allocator; when the arena fills, it is wiped,
//! which a UI redrawing the same strings never notices.

use crate::ttf::{Font, OutlineScratch};
use crate::{Color, Surface};

/// Largest pixel size a glyph may rasterize at. Sized so a whole
/// [`TextRenderer`] stays under 30 KB: it has to fit tight on-chip
/// RAM next to a kernel (the DISCO M7 keeps it in 128 KB DTCM).
pub const MAX_PX: u32 = 40;

const ACC_W: usize = (MAX_PX + 3) as usize;
const ACC_H: usize = (MAX_PX + 3) as usize;
const CACHE_BYTES: usize = 20 * 1024;
const SLOTS: usize = 128;

#[derive(Clone, Copy, Default)]
struct Slot {
    glyph: u16,
    px: u16,
    w: u8,
    h: u8,
    /// Bitmap placement relative to (pen x, baseline y).
    dx: i8,
    dy: i8,
    off: u32,
    used: bool,
}

/// Owns the working memory. Big (about 50 KB): make one, statically,
/// and share it; nothing here depends on which font or surface it is
/// used with.
pub struct TextRenderer {
    acc: [f32; ACC_W * ACC_H],
    cache: [u8; CACHE_BYTES],
    slots: [Slot; SLOTS],
    cache_top: u32,
    outline: OutlineScratch,
    rasterized: u32,
}

impl TextRenderer {
    pub const fn new() -> TextRenderer {
        TextRenderer {
            acc: [0.0; ACC_W * ACC_H],
            cache: [0; CACHE_BYTES],
            slots: [Slot {
                glyph: 0,
                px: 0,
                w: 0,
                h: 0,
                dx: 0,
                dy: 0,
                off: 0,
                used: false,
            }; SLOTS],
            cache_top: 0,
            outline: OutlineScratch::new(),
            rasterized: 0,
        }
    }

    /// How many glyph rasterizations have happened, ever. A UI that
    /// redraws the same strings should see this stop growing after
    /// the first frame; growth per frame means the cache thrashes,
    /// which at soft-float rasterization cost IS the frame budget.
    pub fn raster_count(&self) -> u32 {
        self.rasterized
    }

    /// Draw `text` with the baseline at (x, y); returns the pen
    /// advance in pixels. Pixels blend by coverage against whatever
    /// the surface already shows (via `get_pixel`).
    pub fn draw(
        &mut self,
        s: &mut dyn Surface,
        font: &Font,
        px: u32,
        x: i32,
        y: i32,
        text: &str,
        color: Color,
    ) -> i32 {
        let px = px.min(MAX_PX);
        let scale = px as f32 / font.units_per_em as f32;
        let mut pen = 0f32;
        for c in text.chars() {
            let g = font.glyph_index(c);
            let slot = match self.cached(font, g, px) {
                Some(i) => i,
                None => {
                    pen += font.advance(g) as f32 * scale;
                    continue; // empty glyph (space) or overflow
                }
            };
            let sl = self.slots[slot];
            let gx = x + pen as i32 + sl.dx as i32;
            let gy = y + sl.dy as i32;
            for row in 0..sl.h as i32 {
                for col in 0..sl.w as i32 {
                    let a = self.cache[sl.off as usize + (row * sl.w as i32 + col) as usize];
                    if a != 0 {
                        blend(s, gx + col, gy + row, color, a);
                    }
                }
            }
            pen += font.advance(g) as f32 * scale;
        }
        pen as i32
    }

    /// Pen advance `text` would take at `px`, without drawing.
    pub fn measure(&self, font: &Font, px: u32, text: &str) -> u32 {
        let scale = px.min(MAX_PX) as f32 / font.units_per_em as f32;
        let mut pen = 0f32;
        for c in text.chars() {
            pen += font.advance(font.glyph_index(c)) as f32 * scale;
        }
        pen as u32
    }

    /// Baseline-to-baseline line height at `px`.
    pub fn line_height(&self, font: &Font, px: u32) -> u32 {
        let scale = px as f32 / font.units_per_em as f32;
        ((font.ascender as f32 - font.descender as f32) * scale) as u32 + 1
    }

    /// Find or rasterize (glyph, px); None for glyphs with no ink.
    fn cached(&mut self, font: &Font, glyph: u16, px: u32) -> Option<usize> {
        for (i, s) in self.slots.iter().enumerate() {
            if s.used && s.glyph == glyph && s.px == px as u16 {
                return Some(i);
            }
        }
        let (x0, y0, x1, y1) = font.bbox(glyph)?;
        self.rasterized = self.rasterized.wrapping_add(1);
        let scale = px as f32 / font.units_per_em as f32;
        // Pixel-space box, one pixel of slack each side for AA spill.
        let bx0 = floorf(x0 as f32 * scale) as i32 - 1;
        let by1 = ceilf(y1 as f32 * scale) as i32 + 1;
        let w = (ceilf(x1 as f32 * scale) as i32 + 1 - bx0) as usize + 1;
        let h = (by1 - (floorf(y0 as f32 * scale) as i32 - 1)) as usize + 1;
        if w > ACC_W || h > ACC_H {
            return None;
        }

        self.acc[..w * h].fill(0.0);
        // Outline in bitmap space: y flips (TTF is y-up), origin at
        // the box corner so everything lands inside the scratch.
        let (accw, acch) = (w, h);
        {
            let acc = &mut self.acc;
            let outline = &mut self.outline;
            font.for_each_line(
                glyph,
                scale,
                -scale,
                -(bx0 as f32),
                by1 as f32,
                outline,
                &mut |ax, ay, bx, by| accumulate(acc, accw, acch, ax, ay, bx, by),
            );
        }

        // Claim arena space; a full arena resets wholesale.
        let need = (w * h) as u32;
        if self.cache_top + need > CACHE_BYTES as u32 {
            self.cache_top = 0;
            for s in self.slots.iter_mut() {
                s.used = false;
            }
        }
        let off = self.cache_top;
        self.cache_top += need;

        // Prefix-sum rows into 0..255 coverage. Below 16 px the
        // coverage gets a contrast stretch (an unhinted outline puts
        // 1-px stems between pixel centers as two half-covered
        // columns; pushing mid coverage outward snaps them solid
        // enough to read while keeping the edges soft).
        let stretch = px < 16;
        for row in 0..h {
            let mut sum = 0f32;
            for col in 0..w {
                sum += self.acc[row * w + col];
                let a = absf(sum) * 255.0;
                let mut a = if a >= 255.0 { 255u32 } else { a as u32 };
                if stretch {
                    a = ((a.saturating_sub(24)) * 255 / 200).min(255);
                }
                self.cache[off as usize + row * w + col] = a as u8;
            }
        }

        let slot = self
            .slots
            .iter()
            .position(|s| !s.used)
            .unwrap_or(0); // all used but arena had room: recycle 0
        self.slots[slot] = Slot {
            glyph,
            px: px as u16,
            w: w as u8,
            h: h as u8,
            dx: bx0.clamp(-128, 127) as i8,
            dy: (-by1).clamp(-128, 127) as i8,
            off,
            used: true,
        };
        Some(slot)
    }
}

/// Coverage-weighted blend of `c` over what the surface holds.
///
/// Blending happens in squared-channel space (gamma 2, close enough
/// to sRGB): mixing the stored values directly makes every partial
/// pixel darker than its coverage says, and at small sizes a thin
/// stroke is ALL partial pixels, which is how light-on-dark text
/// turns faint and barely readable. Found on the panel, not in the
/// math, which is why the test suite now checks midpoint brightness.
fn blend(s: &mut dyn Surface, x: i32, y: i32, c: Color, a: u8) {
    if a >= 250 {
        s.put_pixel(x, y, c);
        return;
    }
    let bg = s.get_pixel(x, y).0 as u32;
    let fg = c.0 as u32;
    let a = a as u32;
    let na = 255 - a;
    let mix = |f: u32, b: u32| isqrt((f * f * a + b * b * na + 127) / 255);
    let r = mix(fg >> 11, bg >> 11);
    let g = mix((fg >> 5) & 0x3F, (bg >> 5) & 0x3F);
    let b = mix(fg & 0x1F, bg & 0x1F);
    s.put_pixel(x, y, Color(((r << 11) | (g << 5) | b) as u16));
}

/// Integer square root, inputs stay under 2^12 (squared 6-bit channel).
fn isqrt(v: u32) -> u32 {
    let mut r = 0u32;
    let mut bit = 1u32 << 12;
    let mut n = v;
    while bit > n {
        bit >>= 2;
    }
    while bit != 0 {
        if n >= r + bit {
            n -= r + bit;
            r = (r >> 1) + bit;
        } else {
            r >>= 1;
        }
        bit >>= 2;
    }
    r
}

/// Accumulate one line segment's signed per-pixel area into `buf`
/// (the font-rs technique). Coordinates are bitmap-space pixels.
fn accumulate(buf: &mut [f32], w: usize, h: usize, x0: f32, y0: f32, x1: f32, y1: f32) {
    if y0 == y1 {
        return;
    }
    let (dir, x0, y0, x1, y1) = if y0 < y1 {
        (1.0f32, x0, y0, x1, y1)
    } else {
        (-1.0f32, x1, y1, x0, y0)
    };
    let dxdy = (x1 - x0) / (y1 - y0);
    let mut x = x0;
    if y0 < 0.0 {
        x -= y0 * dxdy;
    }
    let ystart = if y0 < 0.0 { 0 } else { y0 as usize };
    let yend = if y1 > h as f32 { h } else { ceilf(y1) as usize };
    for y in ystart..yend {
        let line = y * w;
        let dy = minf(y as f32 + 1.0, y1) - maxf(y as f32, y0);
        let xnext = x + dxdy * dy;
        let d = dy * dir;
        let (mut lx0, mut lx1) = if x < xnext { (x, xnext) } else { (xnext, x) };
        // Clamp into the row; the +1 spill column exists in the box.
        lx0 = clampf(lx0, 0.0, (w - 1) as f32 - 0.001);
        lx1 = clampf(lx1, 0.0, (w - 1) as f32 - 0.001);
        let x0floor = floorf(lx0);
        let x0i = x0floor as usize;
        let x1ceil = ceilf(lx1);
        let x1i = x1ceil as usize;
        if x1i <= x0i + 1 {
            let xmf = 0.5 * (lx0 + lx1) - x0floor;
            buf[line + x0i] += d * (1.0 - xmf);
            buf[line + x0i + 1] += d * xmf;
        } else {
            let s = 1.0 / (lx1 - lx0);
            let x0f = lx0 - x0floor;
            let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
            let x1f = lx1 - x1ceil + 1.0;
            let am = 0.5 * s * x1f * x1f;
            buf[line + x0i] += d * a0;
            if x1i == x0i + 2 {
                buf[line + x0i + 1] += d * (1.0 - a0 - am);
            } else {
                let a1 = s * (1.5 - x0f);
                buf[line + x0i + 1] += d * (a1 - a0);
                for xi in x0i + 2..x1i - 1 {
                    buf[line + xi] += d * s;
                }
                let a2 = a1 + (x1i - x0i - 3) as f32 * s;
                buf[line + x1i - 1] += d * (1.0 - a2 - am);
            }
            buf[line + x1i] += d * am;
        }
        x = xnext;
    }
}

// f32 helpers: no libm dependency, and these four are trivial.
fn floorf(v: f32) -> f32 {
    let t = v as i32 as f32;
    if v < t { t - 1.0 } else { t }
}

fn ceilf(v: f32) -> f32 {
    let t = v as i32 as f32;
    if v > t { t + 1.0 } else { t }
}

fn absf(v: f32) -> f32 {
    if v < 0.0 { -v } else { v }
}

fn minf(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

fn maxf(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

fn clampf(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo { lo } else if v > hi { hi } else { v }
}
