//! Host-side proof of the TTF engine against the real IBM Plex Sans:
//! parse, map codepoints, rasterize, and blend into a memory surface.
//! The board only re-proves what these already caught.

use thyra_gui::text::TextRenderer;
use thyra_gui::ttf::Font;
use thyra_gui::{Color, Surface};

const PLEX: &[u8] = include_bytes!("../assets/IBMPlexSans-Regular.ttf");

struct Mem {
    w: u32,
    h: u32,
    px: Vec<u16>,
}

impl Surface for Mem {
    fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }
    fn put_pixel(&mut self, x: i32, y: i32, c: Color) {
        if x >= 0 && y >= 0 && (x as u32) < self.w && (y as u32) < self.h {
            self.px[(y as u32 * self.w + x as u32) as usize] = c.0;
        }
    }
    fn get_pixel(&self, x: i32, y: i32) -> Color {
        if x >= 0 && y >= 0 && (x as u32) < self.w && (y as u32) < self.h {
            Color(self.px[(y as u32 * self.w + x as u32) as usize])
        } else {
            Color::BLACK
        }
    }
}

#[test]
fn pie_covers_expected_fractions() {
    use thyra_gui::ui::{Theme, UiState};
    let mut m = Mem {
        w: 100,
        h: 100,
        px: vec![0; 100 * 100],
    };
    let mut st = UiState::new();
    let mut f = st.frame(&mut m, None);
    let _ = Theme::dark();
    f.pie_chart(50, 50, 40, &[(1, Color::RED), (1, Color::GREEN), (2, Color::BLUE)]);
    let count = |c: Color| m.px.iter().filter(|&&p| p == c.0).count() as f64;
    let total = count(Color::RED) + count(Color::GREEN) + count(Color::BLUE);
    assert!(total > 4500.0, "circle area missing ({total})");
    let quarter = count(Color::RED) / total;
    let half = count(Color::BLUE) / total;
    assert!((quarter - 0.25).abs() < 0.03, "red slice {quarter}");
    assert!((half - 0.5).abs() < 0.03, "blue slice {half}");
}

#[test]
fn widgets_draw_and_hit() {
    use thyra_gui::ui::{ListState, TextBox, Theme, UiState};
    use thyra_gui::Rect;
    let mut m = Mem {
        w: 200,
        h: 120,
        px: vec![0; 200 * 120],
    };
    let theme = Theme::dark();
    let mut st = UiState::new();
    let mut tb: TextBox<16> = TextBox::new();
    tb.push('h');
    tb.push('i');
    assert_eq!(tb.as_str(), "hi");
    let mut ls = ListState::new();

    // Frame 1: tap row 1 of the list.
    let mut f = st.frame(&mut m, Some((100, 75)));
    let hit = f.textbox(Rect::new(4, 4, 120, 24), &tb, true, &theme);
    assert!(!hit);
    let sel = f.list(
        Rect::new(4, 40, 150, 60),
        &["one", "two", "three"],
        &mut ls,
        20,
        &theme,
    );
    assert_eq!(sel, Some(1));
    // Frame 2: finger still down, no new tap edge.
    let mut f = st.frame(&mut m, Some((100, 75)));
    let sel = f.list(
        Rect::new(4, 40, 150, 60),
        &["one", "two", "three"],
        &mut ls,
        20,
        &theme,
    );
    assert_eq!(sel, None);
    assert_eq!(ls.selected, Some(1));
    assert!(m.px.iter().any(|&p| p != 0));
}

#[test]
fn parses_and_maps() {
    let f = Font::parse(PLEX).expect("parse Plex Sans");
    assert!(f.units_per_em >= 1000);
    for c in ['A', 'g', '0', '!', '~'] {
        assert_ne!(f.glyph_index(c), 0, "no glyph for {c:?}");
    }
    assert!(f.advance(f.glyph_index('W')) > f.advance(f.glyph_index('i')));
}

#[test]
fn rasterizes_visible_text() {
    let f = Font::parse(PLEX).unwrap();
    let mut tr = Box::new(TextRenderer::new());
    let mut m = Mem {
        w: 220,
        h: 48,
        px: vec![0; 220 * 48],
    };
    let adv = tr.draw(&mut m, &f, 32, 4, 38, "Agile 42!", Color::WHITE, );
    assert!(adv > 80, "pen advance {adv} suspiciously small");

    // Ink exists, is bounded, and has smooth (mid-alpha) edges.
    // (Blending is gamma-corrected: partial pixels on black land
    // NEAR-white, so the partial count below uses the full range.)
    let lit = m.px.iter().filter(|&&p| p != 0).count();
    assert!(lit > 300, "only {lit} lit pixels");
    let partial = m
        .px
        .iter()
        .filter(|&&p| p != 0 && p != Color::WHITE.0)
        .count();
    assert!(partial > 100, "no anti-aliased pixels ({partial})");

    // Eyeball print: cargo test -- --nocapture
    for y in 0..m.h {
        let mut line = String::new();
        for x in 0..m.w {
            let v = m.px[(y * m.w + x) as usize];
            line.push(match v >> 12 {
                0 => ' ',
                1..=3 => '.',
                4..=7 => 'o',
                8..=11 => 'O',
                _ => '#',
            });
        }
        println!("{line}");
    }
}
