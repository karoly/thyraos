//! Immediate-mode widgets: the caller redraws its whole UI every
//! frame, and widgets answer questions about the input in the same
//! call that draws them. No retained tree, no ids, no allocation;
//! the only state that survives a frame is [`UiState`] plus whatever
//! per-widget state structs the caller keeps ([`TextBox`],
//! [`ListState`]).
//!
//! Text: a frame opened with [`UiState::frame_with_font`] draws every
//! label through the TTF engine (IBM Plex Sans on the DISCO); without
//! a font it falls back to the embedded 8x8 bitmap font, so the
//! widgets run on the smallest build unchanged.

#[cfg(feature = "ttf")]
use crate::text::TextRenderer;
#[cfg(feature = "ttf")]
use crate::ttf::Font;
use crate::{draw_rect, draw_text, text_width, Color, Rect, Surface};

/// Widget colors. One set per UI; make more for dark/light moods.
#[derive(Clone, Copy)]
pub struct Theme {
    pub background: Color,
    pub text: Color,
    pub button: Color,
    pub button_text: Color,
    pub pressed: Color,
    pub outline: Color,
    pub accent: Color,
    /// Input and data surfaces: text boxes, lists, chart plots.
    pub field: Color,
    /// Selected list rows; must keep `text` readable on top.
    pub selected: Color,
}

impl Theme {
    /// Dark, high-contrast, readable on a small panel outdoors.
    pub const fn dark() -> Theme {
        Theme {
            background: Color(0x0841), // near-black blue
            text: Color::WHITE,
            button: Color(0x2104), // dark gray
            button_text: Color::WHITE,
            pressed: Color(0x04A0), // green-ish
            outline: Color(0x8410), // mid gray
            accent: Color::CYAN,
            field: Color::BLACK,
            selected: Color(0x04A0),
        }
    }

    /// IBM Carbon's White theme, its standard tokens quantized to
    /// RGB565: Blue 60 primary (#0f62fe, active Blue 80 #002d9c),
    /// Gray 100 text (#161616), field-01 (#f4f4f4), Gray 50 borders
    /// (#8d8d8d), Gray 20 selection (#e0e0e0).
    pub const fn carbon_light() -> Theme {
        Theme {
            background: Color::rgb(0xFF, 0xFF, 0xFF),
            text: Color::rgb(0x16, 0x16, 0x16),
            button: Color::rgb(0x0F, 0x62, 0xFE),
            button_text: Color::WHITE,
            pressed: Color::rgb(0x00, 0x2D, 0x9C),
            outline: Color::rgb(0x8D, 0x8D, 0x8D),
            accent: Color::rgb(0x0F, 0x62, 0xFE),
            field: Color::rgb(0xF4, 0xF4, 0xF4),
            selected: Color::rgb(0xE0, 0xE0, 0xE0),
        }
    }
}

/// Cross-frame input state. One per UI loop.
#[derive(Default)]
pub struct UiState {
    last: Option<(i32, i32)>,
}

impl UiState {
    pub const fn new() -> UiState {
        UiState { last: None }
    }

    /// Start a frame with bitmap-font text only.
    pub fn frame<'a>(
        &mut self,
        surf: &'a mut dyn Surface,
        touch: Option<(i32, i32)>,
    ) -> Frame<'a> {
        let (pressed_edge, drag) = self.advance(touch);
        Frame {
            surf,
            touch,
            pressed_edge,
            drag,
            #[cfg(feature = "ttf")]
            ttf: None,
        }
    }

    /// Start a frame whose text renders through `font` (TTF).
    #[cfg(feature = "ttf")]
    pub fn frame_with_font<'a>(
        &mut self,
        surf: &'a mut dyn Surface,
        touch: Option<(i32, i32)>,
        tr: &'a mut TextRenderer,
        font: Font<'a>,
    ) -> Frame<'a> {
        let (pressed_edge, drag) = self.advance(touch);
        Frame {
            surf,
            touch,
            pressed_edge,
            drag,
            ttf: Some((tr, font)),
        }
    }

    fn advance(&mut self, touch: Option<(i32, i32)>) -> (bool, Option<(i32, i32)>) {
        let pressed_edge = touch.is_some() && self.last.is_none();
        let drag = match (self.last, touch) {
            (Some((lx, ly)), Some((x, y))) => Some((x - lx, y - ly)),
            _ => None,
        };
        self.last = touch;
        (pressed_edge, drag)
    }
}

/// One frame's drawing context plus input answers. Deliberately NOT
/// generic over the surface: dyn dispatch costs a few cycles per
/// call, while monomorphized widget code lands in the CALLING crate
/// and inherits its optimization level, which on the DISCO meant
/// debug-built pixels and single-digit frame rates.
pub struct Frame<'a> {
    pub surf: &'a mut dyn Surface,
    touch: Option<(i32, i32)>,
    pressed_edge: bool,
    /// Finger movement since last frame, while held.
    drag: Option<(i32, i32)>,
    #[cfg(feature = "ttf")]
    ttf: Option<(&'a mut TextRenderer, Font<'a>)>,
}

impl<'a> Frame<'a> {
    /// The live contact point, if a finger is down this frame.
    pub fn touch(&self) -> Option<(i32, i32)> {
        self.touch
    }

    /// Draw one line of text with its TOP at `y`, sized `px` high;
    /// returns the width. TTF when the frame has a font, 8x8 scaled
    /// otherwise.
    pub fn text(&mut self, x: i32, y: i32, s: &str, px: u32, color: Color) -> u32 {
        #[cfg(feature = "ttf")]
        if let Some((tr, font)) = &mut self.ttf {
            let f = *font;
            let base = y + (f.ascender as i64 * px as i64
                / (f.ascender as i64 - f.descender as i64)) as i32;
            return tr.draw(self.surf, &f, px, x, base, s, color) as u32;
        }
        let scale = (px / 8).max(1);
        draw_text(self.surf, x, y, s, color, scale)
    }

    /// Width `s` would take at `px` without drawing it.
    pub fn text_w(&mut self, s: &str, px: u32) -> u32 {
        #[cfg(feature = "ttf")]
        if let Some((tr, font)) = &self.ttf {
            return tr.measure(font, px, s);
        }
        text_width(s, (px / 8).max(1))
    }

    pub fn label(&mut self, x: i32, y: i32, s: &str, px: u32, color: Color) {
        self.text(x, y, s, px, color);
    }

    /// Draw a button; true exactly on the frame a tap lands inside it.
    ///
    /// Carbon-shaped: square, borderless, 14 px label left-aligned at
    /// the 16 px spacing token when the button has room, centered when
    /// compact (keyboard keys).
    pub fn button(&mut self, r: Rect, s: &str, theme: &Theme) -> bool {
        let held = self.touch.map(|(x, y)| r.contains(x, y)).unwrap_or(false);
        let fill = if held { theme.pressed } else { theme.button };
        self.surf.fill_rect(r, fill);
        let px = 14;
        let tw = self.text_w(s, px);
        let tx = if r.w >= tw + 48 {
            r.x + 16
        } else {
            r.x + (r.w.saturating_sub(tw) / 2) as i32
        };
        let ty = r.y + (r.h.saturating_sub(px) / 2) as i32 - 1;
        self.text(tx, ty, s, px, theme.button_text);
        held && self.pressed_edge
    }

    /// A progress bar, `permille` of the way full: a borderless
    /// Carbon-style track (8 px, vertically centered in `r`) with an
    /// accent fill.
    pub fn progress(&mut self, r: Rect, permille: u32, theme: &Theme) {
        let track_h = 8u32.min(r.h);
        let ty = r.y + ((r.h - track_h) / 2) as i32;
        self.surf
            .fill_rect(Rect::new(r.x, ty, r.w, track_h), theme.selected);
        let w = (r.w as u64 * permille.min(1000) as u64 / 1000) as u32;
        self.surf.fill_rect(Rect::new(r.x, ty, w, track_h), theme.accent);
    }

    /// Single-line text box. Draws `tb`, a caret when `focused`, and
    /// returns true when tapped (the caller decides what has focus).
    pub fn textbox<const N: usize>(
        &mut self,
        r: Rect,
        tb: &TextBox<N>,
        focused: bool,
        theme: &Theme,
    ) -> bool {
        // Carbon text input: a filled field with only a bottom
        // border, 1 px strong gray at rest, 2 px accent focused.
        self.surf.fill_rect(r, theme.field);
        let (bh, bc) = if focused { (2, theme.accent) } else { (1, theme.outline) };
        self.surf.fill_rect(
            Rect::new(r.x, r.y + r.h as i32 - bh as i32, r.w, bh),
            bc,
        );
        let px = 14;
        let pad = 16;
        let w = self.text(r.x + pad, r.y + (r.h as i32 - px as i32) / 2, tb.as_str(), px, theme.text);
        if focused {
            let cx = r.x + pad + w as i32 + 1;
            self.surf.fill_rect(
                Rect::new(cx, r.y + 4, 2, r.h.saturating_sub(8)),
                theme.accent,
            );
        }
        self.touch
            .map(|(x, y)| r.contains(x, y))
            .unwrap_or(false)
            && self.pressed_edge
    }

    /// Scrollable, tappable list. Tap selects (returned once, and kept
    /// in `st.selected`); a held drag scrolls. Rows partially outside
    /// the rect are not drawn, so keep `r.h` a multiple of `row_h` for
    /// the tidiest look.
    pub fn list(
        &mut self,
        r: Rect,
        items: &[&str],
        st: &mut ListState,
        row_h: u32,
        theme: &Theme,
    ) -> Option<usize> {
        self.surf.fill_rect(r, theme.field);

        let total = items.len() as i32 * row_h as i32;
        let max_scroll = (total - r.h as i32).max(0);
        let inside = self.touch.map(|(x, y)| r.contains(x, y)).unwrap_or(false);
        if inside {
            if let Some((_, dy)) = self.drag {
                st.scroll = (st.scroll - dy).clamp(0, max_scroll);
            }
        }

        let mut tapped = None;
        if inside && self.pressed_edge {
            let (_, ty) = self.touch.unwrap();
            let idx = ((ty - r.y + st.scroll) / row_h as i32) as usize;
            if idx < items.len() {
                st.selected = Some(idx);
                tapped = Some(idx);
            }
        }

        let px = 14;
        let first = (st.scroll / row_h as i32) as usize;
        for (i, s) in items.iter().enumerate().skip(first) {
            let y = r.y + i as i32 * row_h as i32 - st.scroll;
            if y < r.y || y + row_h as i32 > r.y + r.h as i32 {
                continue;
            }
            let row = Rect::new(r.x, y, r.w, row_h);
            if st.selected == Some(i) {
                // Carbon selection: filled row plus an accent bar on
                // the leading edge.
                self.surf.fill_rect(row, theme.selected);
                self.surf.fill_rect(Rect::new(r.x, y, 3, row_h), theme.accent);
            }
            // Row separator in the subtle border tone.
            self.surf.fill_rect(
                Rect::new(r.x, y + row_h as i32 - 1, r.w, 1),
                theme.selected,
            );
            self.text(
                r.x + 16,
                y + (row_h as i32 - px as i32) / 2,
                s,
                px,
                theme.text,
            );
        }
        tapped
    }

    /// Polyline chart of one or more series, auto-scaled together so
    /// crossings and interference read truthfully.
    pub fn line_chart(&mut self, r: Rect, series: &[(&[i32], Color)], theme: &Theme) {
        self.surf.fill_rect(r, theme.field);
        draw_rect(self.surf, r, theme.outline);
        let (mut lo, mut hi) = (i32::MAX, i32::MIN);
        for (data, _) in series {
            for &v in *data {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        if lo > hi {
            return; // nothing plottable
        }
        let span = (hi - lo).max(1);
        let inner = r.inset(4);
        for (data, color) in series {
            if data.len() < 2 {
                continue;
            }
            let map = |i: usize, v: i32| -> (i32, i32) {
                let x = inner.x
                    + (i as i64 * (inner.w as i64 - 1) / (data.len() as i64 - 1)) as i32;
                let y = inner.y + inner.h as i32 - 1
                    - ((v - lo) as i64 * (inner.h as i64 - 1) / span as i64) as i32;
                (x, y)
            };
            let mut prev = map(0, data[0]);
            for (i, &v) in data.iter().enumerate().skip(1) {
                let cur = map(i, v);
                line(self.surf, prev, cur, *color);
                prev = cur;
            }
        }
    }

    /// Bars from the floor of `r`, one per sample, on a scale the
    /// caller fixes.
    ///
    /// Fixed rather than fitted, which is the difference between a
    /// spectrum and a line chart: autoscaling redraws every bar when
    /// one channel moves, and makes a quiet band look like a busy one.
    /// Samples outside [`lo`, `hi`] clamp to the ends.
    ///
    /// `marks` is a second series drawn as a notch across each bar
    /// rather than a bar of its own, which is how a held peak reads
    /// against the live value underneath it.
    #[allow(clippy::too_many_arguments)]
    pub fn bar_chart(
        &mut self,
        r: Rect,
        data: &[i32],
        marks: Option<&[i32]>,
        (lo, hi): (i32, i32),
        (fill, mark): (Color, Color),
        theme: &Theme,
    ) {
        self.surf.fill_rect(r, theme.field);
        draw_rect(self.surf, r, theme.outline);
        if data.is_empty() || hi <= lo {
            return;
        }
        let inner = r.inset(2);
        let n = data.len() as i32;
        let span = (hi - lo) as i64;
        // Bar edges come from the running fraction of the width rather
        // than a fixed slot, so the remainder of an uneven division is
        // spread through the row instead of left as a gap at the end:
        // 64 channels in 340 pixels is 5.3 each, and flooring that
        // strands 20 pixels on the right.
        let edge = |i: i32| inner.x + (i as i64 * inner.w as i64 / n as i64) as i32;
        let height = |v: i32| -> i32 {
            let clamped = v.clamp(lo, hi);
            ((clamped - lo) as i64 * inner.h as i64 / span) as i32
        };
        let bottom = inner.y + inner.h as i32;
        for (i, &v) in data.iter().enumerate() {
            let x = edge(i as i32);
            // One pixel of gap wherever a bar is wide enough to spare
            // it: touching bars read as a filled area, not a spectrum.
            let full = edge(i as i32 + 1) - x;
            let bar_w = (if full > 2 { full - 1 } else { full }).max(1) as u32;
            let bh = height(v);
            if bh > 0 {
                self.surf
                    .fill_rect(Rect::new(x, bottom - bh, bar_w, bh as u32), fill);
            }
            if let Some(m) = marks.and_then(|m| m.get(i)) {
                let mh = height(*m);
                // The notch sits on top of the held value, inside the
                // plot: a mark at the ceiling must still be visible.
                let y = (bottom - mh).min(bottom - 1).max(inner.y);
                self.surf.fill_rect(Rect::new(x, y, bar_w, 1), mark);
            }
        }
    }

    /// Pie chart at (`cx`, `cy`): see [`draw_pie`]. Frames redraw
    /// everything; a UI that finds the pie its most expensive draw
    /// can render it into an offscreen [`crate::Rgb565Fb`] with
    /// [`draw_pie`] once per data change and blit it instead.
    pub fn pie_chart(&mut self, cx: i32, cy: i32, radius: u32, slices: &[(u32, Color)]) {
        draw_pie(self.surf, cx, cy, radius, slices);
    }

    /// On-screen keyboard filling `r`: four character rows plus
    /// space, backspace and OK. Keys type into `tb`; returns true
    /// when OK is tapped (the caller closes the keyboard).
    pub fn keyboard<const N: usize>(
        &mut self,
        r: Rect,
        tb: &mut TextBox<N>,
        theme: &Theme,
    ) -> bool {
        const ROWS: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl", "zxcvbnm"];
        self.surf.fill_rect(r, theme.background);
        draw_rect(self.surf, r, theme.outline);
        let row_h = (r.h / 5) as i32;
        let key_w = (r.w / 10) as i32;
        let mut done = false;
        for (ri, row) in ROWS.iter().enumerate() {
            let y = r.y + ri as i32 * row_h + 1;
            let x0 = r.x + (r.w as i32 - row.len() as i32 * key_w) / 2;
            for (ki, ch) in row.chars().enumerate() {
                let kr = Rect::new(
                    x0 + ki as i32 * key_w + 1,
                    y,
                    (key_w - 2) as u32,
                    (row_h - 2) as u32,
                );
                let mut label = [0u8; 4];
                let s = ch.encode_utf8(&mut label);
                if self.button(kr, s, theme) {
                    tb.push(ch);
                }
            }
        }
        // Bottom row: space, backspace, OK, in 10 key-widths.
        let y = r.y + 4 * row_h + 1;
        let x0 = r.x + (r.w as i32 - 10 * key_w) / 2;
        let space = Rect::new(x0 + 1, y, (key_w * 5 - 2) as u32, (row_h - 2) as u32);
        if self.button(space, " ", theme) {
            tb.push(' ');
        }
        let back = Rect::new(x0 + key_w * 5 + 1, y, (key_w * 2 - 2) as u32, (row_h - 2) as u32);
        if self.button(back, "<", theme) {
            tb.backspace();
        }
        let ok = Rect::new(x0 + key_w * 7 + 1, y, (key_w * 3 - 2) as u32, (row_h - 2) as u32);
        if self.button(ok, "OK", theme) {
            done = true;
        }
        done
    }
}

/// Filled pie at (`cx`, `cy`): each value's share of the total,
/// clockwise from 12 o'clock, on any surface. Zero-total draws
/// nothing.
///
/// Per pixel this is two cross products against precomputed slice
/// boundary vectors, nothing more: the first version classified by
/// scanning an angle table per pixel and single-handedly dragged the
/// demo's frame rate down.
pub fn draw_pie(surf: &mut dyn Surface, cx: i32, cy: i32, radius: u32, slices: &[(u32, Color)]) {
    let total: u64 = slices.iter().map(|s| s.0 as u64).sum();
    if total == 0 {
        return;
    }
    let rad = radius as i32;
    let r2 = rad * rad;
    let n = slices.len().min(16);
    // Boundary direction of each cumulative fraction, clockwise
    // from 12 o'clock; bounds[i]..bounds[i+1] frames slice i.
    let mut bounds = [(0i64, 0i64); 17];
    let mut acc = 0u64;
    bounds[0] = dir_of_fraction(0);
    for i in 0..n {
        acc += slices[i].0 as u64;
        bounds[i + 1] = dir_of_fraction((acc * 65536 / total) as u32);
    }
    // Clockwise-ness in screen coordinates (y down): positive
    // means `b` lies clockwise of `a`.
    let cw = |a: (i64, i64), b: (i64, i64)| a.0 * b.1 - a.1 * b.0;
    for py in -rad..=rad {
        for px in -rad..=rad {
            if px * px + py * py > r2 {
                continue;
            }
            let p = (px as i64, py as i64);
            for i in 0..n {
                let (s, e) = (bounds[i], bounds[i + 1]);
                let inside = if cw(s, e) >= 0 {
                    cw(s, p) >= 0 && cw(p, e) >= 0
                } else {
                    // Slice wider than half a turn: everything
                    // not in the (narrow) complement.
                    !(cw(e, p) >= 0 && cw(p, s) >= 0)
                };
                if inside || i == n - 1 {
                    surf.put_pixel(cx + px, cy + py, slices[i].1);
                    break;
                }
            }
        }
    }
}

/// Caller-owned single-line edit buffer for [`Frame::textbox`].
pub struct TextBox<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> TextBox<N> {
    pub const fn new() -> Self {
        TextBox { buf: [0; N], len: 0 }
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    pub fn push(&mut self, c: char) {
        if c.is_ascii() && !c.is_ascii_control() && self.len < N {
            self.buf[self.len] = c as u8;
            self.len += 1;
        }
    }

    pub fn backspace(&mut self) {
        self.len = self.len.saturating_sub(1);
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }
}

/// Caller-owned scroll/selection state for [`Frame::list`].
#[derive(Default)]
pub struct ListState {
    pub scroll: i32,
    pub selected: Option<usize>,
}

impl ListState {
    pub const fn new() -> Self {
        ListState { scroll: 0, selected: None }
    }
}

/// 1-px Bresenham line via put_pixel; charts do not need more.
fn line(s: &mut dyn Surface, (x0, y0): (i32, i32), (x1, y1): (i32, i32), c: Color) {
    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let (mut x, mut y) = (x0, y0);
    let mut err = dx + dy;
    loop {
        s.put_pixel(x, y, c);
        if x == x1 && y == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

const SIN_Q: [i32; 65] = [
    0, 804, 1608, 2410, 3212, 4011, 4808, 5602,
    6393, 7179, 7962, 8739, 9512, 10278, 11039, 11793,
    12539, 13279, 14010, 14732, 15446, 16151, 16846, 17530,
    18204, 18868, 19519, 20159, 20787, 21403, 22005, 22594,
    23170, 23731, 24279, 24811, 25329, 25832, 26319, 26790,
    27245, 27683, 28105, 28510, 28898, 29268, 29621, 29956,
    30273, 30571, 30852, 31113, 31356, 31580, 31785, 31971,
    32137, 32285, 32412, 32521, 32609, 32678, 32728, 32757,
    32767,
];

/// Sine for chart and chart-like animation: a full turn is 256 steps
/// of `t`, amplitude -32767..=32767. Table-driven, no float, wraps.
pub fn sin_turn(t: u32) -> i32 {
    sin256(t) as i32
}

/// sin of `t` where a full turn is 256 steps, in 1.15 fixed point.
fn sin256(t: u32) -> i64 {
    (match (t % 256) / 64 {
        0 => SIN_Q[(t % 64) as usize],
        1 => SIN_Q[(64 - t % 64) as usize],
        2 => -SIN_Q[(t % 64) as usize],
        _ => -SIN_Q[(64 - t % 64) as usize],
    }) as i64
}

/// Direction of a fraction of a turn (0..=65536), clockwise from
/// 12 o'clock, in screen coordinates (y down).
fn dir_of_fraction(f: u32) -> (i64, i64) {
    let t = f * 256 / 65536;
    (sin256(t), -sin256(t + 64))
}
