//! Platform-independent GUI: drawing primitives and immediate-mode
//! widgets over a [`Surface`] any display can implement.
//!
//! The library owns no hardware and no framebuffer. A platform
//! provides the two ends: a `Surface` (pixels going out; the DISCO
//! implements it over its SDRAM framebuffer with DMA2D doing the
//! fills) and an input point per frame (touch, mouse, nothing). In
//! between, everything here is plain arithmetic, so the crate builds
//! identically for every target in the tree.
//!
//! Color is RGB565 throughout: the common denominator of small panels,
//! and what the DISCO's LTDC layer scans out. Text is the embedded 8x8
//! public-domain font (see [`font`]), integer-scaled.
//!
//! Widgets are immediate mode: no retained tree, no allocation. Each
//! frame the caller redraws what it wants and [`ui::UiState`] turns
//! the raw input point into edges ("tapped this frame") that widgets
//! report back. See [`ui`].

#![no_std]

pub mod font;
#[cfg(feature = "ttf")]
pub mod text;
#[cfg(feature = "ttf")]
pub mod ttf;
#[cfg(feature = "widgets")]
pub mod ui;

/// RGB565 color.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Color(pub u16);

impl Color {
    pub const BLACK: Color = Color(0x0000);
    pub const WHITE: Color = Color(0xFFFF);
    pub const RED: Color = Color(0xF800);
    pub const GREEN: Color = Color(0x07E0);
    pub const BLUE: Color = Color(0x001F);
    pub const YELLOW: Color = Color(0xFFE0);
    pub const CYAN: Color = Color(0x07FF);
    pub const MAGENTA: Color = Color(0xF81F);

    /// Pack 8-bit channels into RGB565.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color(((r as u16 & 0xF8) << 8) | ((g as u16 & 0xFC) << 3) | (b as u16 >> 3))
    }
}

/// A rectangle in surface coordinates. Signed position so widgets can
/// hang off any edge; sizes stay unsigned.
#[derive(Clone, Copy)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x
            && py >= self.y
            && px < self.x + self.w as i32
            && py < self.y + self.h as i32
    }

    /// Shrink by `n` pixels on every side (empty if too small).
    pub fn inset(&self, n: u32) -> Rect {
        Rect {
            x: self.x + n as i32,
            y: self.y + n as i32,
            w: self.w.saturating_sub(2 * n),
            h: self.h.saturating_sub(2 * n),
        }
    }
}

/// Somewhere pixels can go. Implementations must treat out-of-bounds
/// coordinates as no-ops: all clipping lives behind this contract, so
/// primitives and widgets never have to care.
pub trait Surface {
    fn size(&self) -> (u32, u32);
    fn put_pixel(&mut self, x: i32, y: i32, c: Color);

    /// What a pixel currently shows; anti-aliased text blends against
    /// it. The default pretends black, which fringes AA glyphs on any
    /// other background: implement it if the framebuffer can read.
    fn get_pixel(&self, _x: i32, _y: i32) -> Color {
        Color::BLACK
    }

    /// Fill a rectangle. The default is the pixel loop; platforms with
    /// a blitter (the DISCO's DMA2D) override this one method and
    /// every widget above accelerates.
    fn fill_rect(&mut self, r: Rect, c: Color) {
        for y in r.y..r.y + r.h as i32 {
            for x in r.x..r.x + r.w as i32 {
                self.put_pixel(x, y, c);
            }
        }
    }
}

/// A framebuffer of little-endian RGB565 pixels in plain memory: the
/// Surface every scanned-out display ends up being. Living here (and
/// not in platform code) matters twice over: it is genuinely
/// platform-independent, and it keeps the per-pixel code compiled in
/// THIS crate, which builds optimized even in debug workspaces. The
/// first DISCO demo implemented this struct in an unoptimized crate
/// and every pixel of every glyph paid for it.
pub struct Rgb565Fb {
    base: *mut u16,
    w: u32,
    h: u32,
    /// Platform fill hook (a 2D blitter like the DISCO's DMA2D):
    /// `(first_pixel_addr, pitch_px, w, h, color)`, return false to
    /// fall back to the CPU loop.
    pub accel_fill: Option<fn(usize, u32, u32, u32, u16) -> bool>,
}

impl Rgb565Fb {
    /// # Safety
    /// `base` must point at `w * h` writable u16 pixels that outlive
    /// the surface and belong to it (nothing else writes there,
    /// except a display controller reading concurrently).
    pub const unsafe fn new(base: *mut u16, w: u32, h: u32) -> Rgb565Fb {
        Rgb565Fb { base, w, h, accel_fill: None }
    }

    pub fn base_addr(&self) -> usize {
        self.base as usize
    }

    /// Repoint at another buffer of the same geometry (page flipping).
    ///
    /// # Safety
    /// Same contract as [`Rgb565Fb::new`].
    pub unsafe fn set_base(&mut self, base: *mut u16) {
        self.base = base;
    }
}

impl Surface for Rgb565Fb {
    fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    fn put_pixel(&mut self, x: i32, y: i32, c: Color) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        // SAFETY: bounds-checked against the constructor's contract.
        unsafe {
            self.base
                .add(y as usize * self.w as usize + x as usize)
                .write_volatile(c.0)
        };
    }

    fn get_pixel(&self, x: i32, y: i32) -> Color {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return Color::BLACK;
        }
        // SAFETY: bounds-checked against the constructor's contract.
        Color(unsafe {
            self.base
                .add(y as usize * self.w as usize + x as usize)
                .read_volatile()
        })
    }

    fn fill_rect(&mut self, r: Rect, c: Color) {
        let x0 = r.x.max(0);
        let y0 = r.y.max(0);
        let x1 = (r.x + r.w as i32).min(self.w as i32);
        let y1 = (r.y + r.h as i32).min(self.h as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (cw, ch) = ((x1 - x0) as u32, (y1 - y0) as u32);
        if let Some(accel) = self.accel_fill {
            let dst = self.base as usize + (y0 as usize * self.w as usize + x0 as usize) * 2;
            if accel(dst, self.w, cw, ch, c.0) {
                return;
            }
        }
        for y in y0..y1 {
            let row = unsafe { self.base.add(y as usize * self.w as usize + x0 as usize) };
            for i in 0..cw as usize {
                // SAFETY: row bounds established above.
                unsafe { row.add(i).write_volatile(c.0) };
            }
        }
    }
}

/// A 1-pixel rectangle outline.
pub fn draw_rect(s: &mut dyn Surface, r: Rect, c: Color) {
    s.fill_rect(Rect::new(r.x, r.y, r.w, 1), c);
    s.fill_rect(Rect::new(r.x, r.y + r.h as i32 - 1, r.w, 1), c);
    s.fill_rect(Rect::new(r.x, r.y, 1, r.h), c);
    s.fill_rect(Rect::new(r.x + r.w as i32 - 1, r.y, 1, r.h), c);
}

/// Draw `text` with its top-left at (x, y), each glyph 8x8 scaled by
/// `scale`. Unknown bytes render as spaces. Returns the width drawn.
pub fn draw_text(s: &mut dyn Surface, x: i32, y: i32, text: &str, c: Color, scale: u32) -> u32 {
    let scale = scale.max(1);
    let mut cx = x;
    for b in text.bytes() {
        let glyph = font::GLYPHS
            .get(b.wrapping_sub(font::FIRST) as usize)
            .unwrap_or(&font::GLYPHS[0]);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..8u32 {
                if bits & (1 << col) != 0 {
                    s.fill_rect(
                        Rect::new(
                            cx + (col * scale) as i32,
                            y + (row as u32 * scale) as i32,
                            scale,
                            scale,
                        ),
                        c,
                    );
                }
            }
        }
        cx += (8 * scale) as i32;
    }
    (cx - x) as u32
}

/// Width `text` would occupy at `scale` (glyphs are fixed 8 wide).
pub const fn text_width(text: &str, scale: u32) -> u32 {
    text.len() as u32 * 8 * scale
}
