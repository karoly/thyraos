// Quick probe: does the demo's text working set fit the glyph cache?
use thyra_gui::text::TextRenderer;
use thyra_gui::ttf::Font;
use thyra_gui::{Color, Surface};

struct Null;
impl Surface for Null {
    fn size(&self) -> (u32, u32) { (480, 272) }
    fn put_pixel(&mut self, _: i32, _: i32, _: Color) {}
}

#[test]
fn demo_working_set_fits_cache() {
    let font = Font::parse(include_bytes!("../assets/IBMPlexSans-Regular.ttf")).unwrap();
    let mut tr = Box::new(TextRenderer::new());
    let mut s = Null;
    let pass = |tr: &mut TextRenderer, s: &mut Null| {
        tr.draw(s, &font, 26, 0, 30, "IBM Plex Sans", Color::WHITE);
        tr.draw(s, &font, 13, 0, 30, "rasterized on the M7", Color::WHITE);
        tr.draw(s, &font, 14, 0, 30, "48 fps", Color::WHITE);
        for k in ["A", "B", "C", "<"] { tr.draw(s, &font, 13, 0, 30, k, Color::WHITE); }
        tr.draw(s, &font, 18, 0, 30, "EXIT", Color::WHITE);
        for it in ["alpha", "bravo", "charlie", "delta"] {
            tr.draw(s, &font, 13, 0, 30, it, Color::WHITE);
        }
        tr.draw(s, &font, 18, 0, 30, "ABC", Color::WHITE);
    };
    pass(&mut tr, &mut s);
    let after_warm = tr.raster_count();
    pass(&mut tr, &mut s);
    let after_second = tr.raster_count();
    println!("rasterizations: warmup {after_warm}, second pass {}", after_second - after_warm);
    assert_eq!(after_second, after_warm, "cache thrashes: working set exceeds arena");
}
