//! The ThyraOS SoC's display path: the framebuffer the gateware scans
//! out over HDMI, and the blitter that fills and copies its pixels.
//!
//! The framebuffer is 640x480 RGB565 at the board tree's `FRAMEBUFFER`
//! region; the 1 MiB region holds 600 KiB of it and leaves 424 KiB
//! after it that nothing scans out, which `gpu test` uses as scratch so
//! it can prove the blitter with nothing attached to the HDMI port.
//!
//! Caches: the CPU's code and data run through an L1 and a write-back
//! L2, and the scanout and the blitter see neither. So the CPU reaches
//! pixels only through the SDRAM's uncached alias (the board tree's
//! `DRAM_UNCACHED_OFFSET`): a pixel it writes there is in SDRAM, and a
//! pixel it reads there is what the blitter left. The blitter takes the
//! alias's addresses as they are.

use board_current as board;
use thyra_drivers::thyra_blitter::{Blitter, Rect16};
use thyra_gui::{Color, Rect, Rgb565Fb, Surface};
use thyra_kernel::kprintln;

pub const WIDTH: u32 = 640;
pub const HEIGHT: u32 = 480;
const PITCH: usize = WIDTH as usize * 2;
const FB_BYTES: usize = PITCH * HEIGHT as usize;

static BLIT: Blitter = unsafe { Blitter::new(board::BLITTER.base) };

/// Serialises users of the one blitter: a register sequence from two
/// threads at once would interleave into nonsense.
static BLIT_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn with_blitter<R>(f: impl FnOnce(&Blitter) -> R) -> R {
    use core::sync::atomic::Ordering;
    while BLIT_LOCK
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        thyra_kernel::sched::yield_now();
    }
    let r = f(&BLIT);
    BLIT_LOCK.store(false, Ordering::Release);
    r
}

/// The framebuffer as the CPU must address it: through the uncached
/// alias, never through the L2.
fn fb_base() -> usize {
    board::FRAMEBUFFER.base + board::DRAM_UNCACHED_OFFSET
}

// ---- scanout ---------------------------------------------------------------

const DMA_BASE: usize = 0x00;
const DMA_LENGTH: usize = 0x04;
const DMA_ENABLE: usize = 0x08;

fn video(off: usize) -> *mut u32 {
    (board::VIDEO_DMA.base + off) as *mut u32
}

/// Point the scanout at the framebuffer and start it. Idempotent.
pub fn scanout(on: bool) {
    unsafe {
        core::ptr::write_volatile(video(DMA_BASE), fb_base() as u32);
        core::ptr::write_volatile(video(DMA_LENGTH), FB_BYTES as u32);
        core::ptr::write_volatile(video(DMA_ENABLE), on as u32);
    }
}

// ---- the GUI surface -------------------------------------------------------

/// `Rgb565Fb`'s fill hook. Every surface this SoC makes is in DRAM,
/// which the blitter reaches, so it never declines.
fn accel_fill(dst: usize, pitch_px: u32, w: u32, h: u32, color: u16) -> bool {
    with_blitter(|b| b.fill(Rect16 { addr: dst, pitch: pitch_px as usize * 2 }, w, h, color));
    true
}

/// The screen as a GUI surface, with fills going to the blitter.
pub fn surface() -> Rgb565Fb {
    // SAFETY: the board tree sets the region aside for exactly this.
    let mut fb = unsafe { Rgb565Fb::new(fb_base() as *mut u16, WIDTH, HEIGHT) };
    fb.accel_fill = Some(accel_fill);
    fb
}

// ---- self-test -------------------------------------------------------------

/// A scratch surface in the unscanned tail of the region: 256x200
/// pixels with a pitch wider than a row, so a blit that ignores the
/// stride shows up.
const T_W: i32 = 256;
const T_H: i32 = 200;
const T_PITCH: usize = 600;

fn t_base() -> usize {
    fb_base() + FB_BYTES
}

fn t_addr(x: i32, y: i32) -> usize {
    t_base() + y as usize * T_PITCH + x as usize * 2
}

/// The known starting picture: every pixel distinct within a row and
/// between neighbouring rows.
fn pattern(x: i32, y: i32) -> u16 {
    (x as u16).wrapping_mul(31) ^ (y as u16).wrapping_mul(0x0801) ^ 0x5a5a
}

fn paint_pattern() {
    for y in 0..T_H {
        for x in 0..T_W {
            unsafe { (t_addr(x, y) as *mut u16).write_volatile(pattern(x, y)) };
        }
    }
}

/// Compare the scratch surface against `expect`; returns the first
/// mismatch.
fn verify(expect: impl Fn(i32, i32) -> u16) -> Option<(i32, i32, u16, u16)> {
    for y in 0..T_H {
        for x in 0..T_W {
            let got = unsafe { (t_addr(x, y) as *const u16).read_volatile() };
            let want = expect(x, y);
            if got != want {
                return Some((x, y, got, want));
            }
        }
    }
    None
}

fn inside(x: i32, y: i32, rx: i32, ry: i32, w: i32, h: i32) -> bool {
    x >= rx && x < rx + w && y >= ry && y < ry + h
}

fn rect(x: i32, y: i32) -> Rect16 {
    Rect16 { addr: t_addr(x, y), pitch: T_PITCH }
}

/// Each case paints the pattern, runs one operation, and checks every
/// pixel of the scratch surface against what that operation must have
/// produced from the pattern: the rectangle and nothing else.
fn self_test() -> bool {
    let mut ok = true;
    let mut report = |name: &str, r: Option<(i32, i32, u16, u16)>| match r {
        None => kprintln!("  pass  {name}"),
        Some((x, y, got, want)) => {
            ok = false;
            kprintln!("  FAIL  {name}: ({x},{y}) is {got:#06x}, expected {want:#06x}");
        }
    };

    // Fills at odd positions and widths, including a single pixel.
    for &(rx, ry, w, h, c) in &[(3, 5, 17, 9, 0xf800u16), (0, 0, 256, 1, 0x07e0), (255, 199, 1, 1, 0x001f), (1, 1, 254, 198, 0xffff)] {
        paint_pattern();
        with_blitter(|b| b.fill(rect(rx, ry), w as u32, h as u32, c));
        let name = alloc_name(b"fill ", rx, ry, w, h);
        report(name.as_str(), verify(|x, y| if inside(x, y, rx, ry, w, h) { c } else { pattern(x, y) }));
    }

    // Copies: apart, and overlapping in every direction a scroll goes.
    for &(sx, sy, dx, dy, w, h) in &[
        (10, 10, 120, 100, 50, 40), // disjoint
        (20, 20, 21, 20, 100, 50),  // one pixel right: needs reverse
        (21, 20, 20, 20, 100, 50),  // one pixel left
        (0, 10, 0, 11, 256, 150),   // one row down, full width: reverse
        (0, 11, 0, 10, 256, 150),   // one row up
        (30, 30, 37, 45, 90, 80),   // down-right diagonal
        (37, 45, 30, 30, 90, 80),   // up-left diagonal
    ] {
        paint_pattern();
        with_blitter(|b| b.copy(rect(dx, dy), rect(sx, sy), w as u32, h as u32));
        let name = alloc_name(b"copy by ", dx - sx, dy - sy, w, h);
        report(
            name.as_str(),
            verify(|x, y| {
                if inside(x, y, dx, dy, w, h) {
                    pattern(x - dx + sx, y - dy + sy)
                } else {
                    pattern(x, y)
                }
            }),
        );
    }
    // Uploads from the staging SRAM, plain and scaled: a source image
    // whose every pixel is known, blown up into the scratch surface.
    let stage = board::STAGING.base;
    let src_px = |sx: i32, sy: i32| (sx as u16).wrapping_mul(0x0841) ^ (sy as u16).wrapping_mul(0x1f) ^ 0xa5a5;
    for &(rx, ry, sw, sh, kx, ky) in &[(5, 7, 40, 20, 1, 1), (1, 2, 30, 15, 3, 2), (0, 0, 32, 25, 8, 8), (11, 3, 17, 9, 4, 1)] {
        // Source rows at a pitch wider than they are, so a stride
        // mistake shows.
        let spitch = (sw as usize + 3) * 2;
        for sy in 0..sh {
            for sx in 0..sw {
                unsafe { ((stage + sy as usize * spitch + sx as usize * 2) as *mut u16).write_volatile(src_px(sx, sy)) };
            }
        }
        paint_pattern();
        let (w, h) = (sw * kx, sh * ky);
        with_blitter(|b| {
            b.upload_start(rect(rx, ry), Rect16 { addr: stage, pitch: spitch }, w as u32, h as u32, kx as u32, ky as u32);
            b.wait();
        });
        let name = alloc_name(b"upload ", sw, sh, kx, ky);
        report(
            name.as_str(),
            verify(|x, y| if inside(x, y, rx, ry, w, h) { src_px((x - rx) / kx, (y - ry) / ky) } else { pattern(x, y) }),
        );

        // The same source rotated 180 degrees: its last pixel top-left.
        paint_pattern();
        with_blitter(|b| {
            b.upload_rotated_start(rect(rx, ry), Rect16 { addr: stage, pitch: spitch }, w as u32, h as u32, kx as u32, ky as u32);
            b.wait();
        });
        let name = alloc_name(b"rotated ", sw, sh, kx, ky);
        report(
            name.as_str(),
            verify(|x, y| {
                if inside(x, y, rx, ry, w, h) {
                    src_px(sw - 1 - (x - rx) / kx, sh - 1 - (y - ry) / ky)
                } else {
                    pattern(x, y)
                }
            }),
        );
    }
    ok
}

/// A small fixed-size label for a case, with no allocator.
struct Label {
    buf: [u8; 40],
    len: usize,
}

impl Label {
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

impl core::fmt::Write for Label {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

fn alloc_name(prefix: &[u8], a: i32, b: i32, c: i32, d: i32) -> Label {
    use core::fmt::Write;
    let mut l = Label { buf: [0; 40], len: 0 };
    let _ = l.write_str(core::str::from_utf8(prefix).unwrap_or(""));
    let _ = write!(l, "{a},{b} {c}x{d}");
    l
}

// ---- benchmark -------------------------------------------------------------

fn mcycle() -> u32 {
    let v: u32;
    unsafe { core::arch::asm!("csrr {}, mcycle", out(reg) v) };
    v
}

fn bench() {
    let hz = match thyra_kernel::measure_cpu_hz() {
        0 => 50_000_000,
        h => h,
    };
    let mbps = |bytes: usize, cyc: u32| (bytes as u64 * hz as u64 / cyc.max(1) as u64 / 1_000_000) as u32;
    let us = |cyc: u32| (cyc as u64 * 1_000_000 / hz as u64) as u32;
    let full = Rect16 { addr: fb_base(), pitch: PITCH };

    with_blitter(|b| b.fill(full, WIDTH, HEIGHT, 0x0000));
    let blit = with_blitter(|b| b.last_cycles());
    kprintln!("  blitter fill 640x480   {:>7} us  {:>4} MB/s", us(blit), mbps(FB_BYTES, blit));

    let t0 = mcycle();
    let p = fb_base() as *mut u32;
    for i in 0..FB_BYTES / 4 {
        unsafe { p.add(i).write_volatile(0) };
    }
    let cpu = mcycle().wrapping_sub(t0);
    kprintln!("  CPU fill 640x480       {:>7} us  {:>4} MB/s  (32-bit stores)", us(cpu), mbps(FB_BYTES, cpu));

    // The CPU's store and load cost into the staging SRAM, against the
    // DRAM figure above.
    let st = board::STAGING.base as *mut u32;
    let n = 4096; // 16 KiB of words
    let t0 = mcycle();
    for i in 0..n {
        unsafe { st.add(i).write_volatile(i as u32) };
    }
    let wr = mcycle().wrapping_sub(t0);
    let t0 = mcycle();
    let mut acc = 0u32;
    for i in 0..n {
        acc = acc.wrapping_add(unsafe { st.add(i).read_volatile() });
    }
    let rd = mcycle().wrapping_sub(t0);
    core::hint::black_box(acc);
    kprintln!(
        "  CPU staging SRAM        store {}.{} cyc/word, load {}.{} cyc/word",
        wr / n as u32, (wr % n as u32) * 10 / n as u32, rd / n as u32, (rd % n as u32) * 10 / n as u32,
    );

    // Scroll the whole screen up one row: an overlapping copy.
    with_blitter(|b| {
        b.copy(full, Rect16 { addr: fb_base() + PITCH, pitch: PITCH }, WIDTH, HEIGHT - 1)
    });
    let scroll = with_blitter(|b| b.last_cycles());
    let moved = PITCH * (HEIGHT as usize - 1);
    kprintln!("  blitter scroll 640x479 {:>7} us  {:>4} MB/s  (read + write)", us(scroll), mbps(moved, scroll));
}

// ---- something to look at --------------------------------------------------

fn demo() {
    scanout(true);
    let mut s = surface();
    s.fill_rect(Rect::new(0, 0, WIDTH, HEIGHT), Color(0x0000));
    // SMPTE-ish colour bars across the top two thirds.
    const BARS: [u16; 8] = [0xffff, 0xffe0, 0x07ff, 0x07e0, 0xf81f, 0xf800, 0x001f, 0x0000];
    let bw = WIDTH / BARS.len() as u32;
    for (i, &c) in BARS.iter().enumerate() {
        s.fill_rect(Rect::new(i as i32 * bw as i32, 0, bw, 300), Color(c));
    }
    // A grey ramp beneath, 32 steps of the 5-bit channels.
    for i in 0..32u32 {
        let g = (i as u16) << 11 | (i as u16 * 2) << 5 | i as u16;
        s.fill_rect(Rect::new((i * 20) as i32, 300, 20, 60), Color(g));
    }
    thyra_gui::draw_rect(&mut s, Rect::new(8, 372, WIDTH - 16, 100), Color(0xffff));
    thyra_gui::draw_text(&mut s, 24, 390, "ThyraOS on the iCESugar Pro", Color(0xffff), 3);
    thyra_gui::draw_text(&mut s, 24, 430, "RV32IMAC + blitter, 640x480 RGB565 over HDMI", Color(0x07e0), 2);
}

thyra_cmd::command!(
    "gpu",
    "gpu on|off | test | bench | demo | fill x y w h rgb565 | copy sx sy dx dy w h",
    |args| {
        let mut it = args.split_whitespace();
        let mut num = || it.next().and_then(|t| {
            if let Some(h) = t.strip_prefix("0x") { u32::from_str_radix(h, 16).ok() } else { t.parse().ok() }
        });
        match args.split_whitespace().next().unwrap_or("") {
            "on" => scanout(true),
            "off" => scanout(false),
            "test" => {
                kprintln!("blitter self-test (scratch behind the visible framebuffer):");
                let ok = self_test();
                kprintln!("{}", if ok { "all passed" } else { "FAILED" });
            }
            "bench" => bench(),
            "demo" => demo(),
            "fill" => {
                let _ = num();
                match (num(), num(), num(), num(), num()) {
                    (Some(x), Some(y), Some(w), Some(h), Some(c)) => {
                        surface().fill_rect(Rect::new(x as i32, y as i32, w, h), Color(c as u16));
                        kprintln!("filled in {} cycles", with_blitter(|b| b.last_cycles()));
                    }
                    _ => kprintln!("usage: gpu fill x y w h rgb565"),
                }
            }
            "copy" => {
                let _ = num();
                match (num(), num(), num(), num(), num(), num()) {
                    (Some(sx), Some(sy), Some(dx), Some(dy), Some(w), Some(h))
                        if sx + w <= WIDTH && dx + w <= WIDTH && sy + h <= HEIGHT && dy + h <= HEIGHT =>
                    {
                        let at = |x: u32, y: u32| Rect16 { addr: fb_base() + y as usize * PITCH + x as usize * 2, pitch: PITCH };
                        with_blitter(|b| b.copy(at(dx, dy), at(sx, sy), w, h));
                        kprintln!("copied in {} cycles", with_blitter(|b| b.last_cycles()));
                    }
                    _ => kprintln!("usage: gpu copy sx sy dx dy w h (inside 640x480)"),
                }
            }
            _ => kprintln!("usage: gpu on|off | test | bench | demo | fill x y w h rgb565 | copy sx sy dx dy w h"),
        }
    }
);
