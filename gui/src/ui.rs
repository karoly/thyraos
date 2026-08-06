//! Immediate-mode widgets: the caller redraws its whole UI every
//! frame, and widgets answer questions about the input in the same
//! call that draws them. No retained tree, no ids, no allocation;
//! the only state that survives a frame is [`UiState`], which turns
//! the raw input point into a press edge.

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

    /// Start a frame: `touch` is the current contact point, if any.
    /// The returned [`Frame`] borrows the surface and answers widget
    /// queries against this frame's input.
    pub fn frame<'a, S: Surface>(
        &mut self,
        surf: &'a mut S,
        touch: Option<(i32, i32)>,
    ) -> Frame<'a, S> {
        let pressed_edge = touch.is_some() && self.last.is_none();
        self.last = touch;
        Frame {
            surf,
            touch,
            pressed_edge,
        }
    }
}

/// One frame's drawing context plus input answers.
pub struct Frame<'a, S: Surface> {
    pub surf: &'a mut S,
    touch: Option<(i32, i32)>,
    pressed_edge: bool,
}

impl<'a, S: Surface> Frame<'a, S> {
    /// The live contact point, if a finger is down this frame.
    pub fn touch(&self) -> Option<(i32, i32)> {
        self.touch
    }

    pub fn label(&mut self, x: i32, y: i32, text: &str, color: Color, scale: u32) {
        draw_text(self.surf, x, y, text, color, scale);
    }

    /// Draw a button; true exactly on the frame a tap lands inside it.
    /// A held finger keeps it visually pressed but fires only once.
    pub fn button(&mut self, r: Rect, text: &str, theme: &Theme) -> bool {
        let held = self.touch.map(|(x, y)| r.contains(x, y)).unwrap_or(false);
        let fill = if held { theme.pressed } else { theme.button };
        self.surf.fill_rect(r, fill);
        draw_rect(self.surf, r, theme.outline);
        let scale = 2;
        let tx = r.x + ((r.w.saturating_sub(text_width(text, scale))) / 2) as i32;
        let ty = r.y + ((r.h.saturating_sub(8 * scale)) / 2) as i32;
        draw_text(self.surf, tx, ty, text, theme.button_text, scale);
        held && self.pressed_edge
    }

    /// A progress bar, `permille` of the way full.
    pub fn progress(&mut self, r: Rect, permille: u32, theme: &Theme) {
        self.surf.fill_rect(r, theme.background);
        draw_rect(self.surf, r, theme.outline);
        let inner = r.inset(2);
        let w = (inner.w as u64 * permille.min(1000) as u64 / 1000) as u32;
        self.surf
            .fill_rect(Rect::new(inner.x, inner.y, w, inner.h), theme.accent);
    }
}
