//! `julia`: an animated Julia set on the HDMI framebuffer, as a
//! benchmark of the whole display path.
//!
//! The core has no FPU, so the arithmetic is fixed point: Q13 in 32-bit
//! integers. That fits without overflow because an orbit is abandoned
//! as soon as |z| > 2: the largest value a square is ever taken of is
//! one step past that (|z| < 4.8, 39 300 in Q13), and 39 300 squared is
//! 1.55e9, inside an i32. Each iteration is then three single-cycle
//! multiplies and some adds.
//!
//! A Julia set is symmetric under z -> -z, so with a pixel grid centred
//! on the origin pixel (x, y) and pixel (W-1-x, H-1-y) take the same
//! number of iterations: only the top half is computed.
//!
//! The parameter c travels round a circle of radius 0.7885, the classic
//! path through the connected sets, and the palette (black, blue, white,
//! yellow, round again) shifts with it.
//!
//! `julia [scale] [frames] [exact|subdiv]`: scale 1, 2, 4 or 8 renders
//! at 640x480 divided by it, each computed pixel drawn as a scale x
//! scale block; frames 0 (the default) runs until a key is pressed. The
//! frame rate is drawn in the corner and printed every ten frames; the
//! summary at the end gives the average, where the time went and how
//! much of the picture was computed.
//!
//! Two renderers. `exact` computes every pixel, in bands of rows.
//! `subdiv` is rectangle subdivision (Mariani-Silver): it computes the
//! borders of ever smaller rectangles and fills the inside of any whose
//! border is one colour; much less arithmetic, but more bookkeeping,
//! and it can miss a filament that crosses a rectangle without touching
//! its border. By default each scale gets whichever measured faster:
//! see the command below for the numbers.
//!
//! The CPU stores nothing into DRAM. A store off the core costs it about
//! 7 cycles wherever it goes (the data cache writes through, with no
//! write buffer), so it writes each pixel once, into the staging SRAM,
//! and the blitter does the rest: scaling up, the rotated copy for the
//! bottom half, and big uniform fills.

use crate::gpu;
use board_current as board;
use thyra_gui::{Color, Rect, Surface};
use thyra_kernel::kprintln;

/// Q13; the asm in `escape` shifts by 13 and 12 literally.
const FRAC: u32 = 13;
const BAILOUT: i32 = 4 << FRAC;
const MAX_ITER: u32 = 48;
/// |c| in Q13: 0.7885.
const C_RADIUS: i32 = 6459;

/// sin(2 pi i / 256) in Q14.
static SIN: [i32; 256] = [
    0, 402, 804, 1205, 1606, 2006, 2404, 2801, 3196, 3590, 3981, 4370, 4756, 5139, 5520, 5897,
    6270, 6639, 7005, 7366, 7723, 8076, 8423, 8765, 9102, 9434, 9760, 10080, 10394, 10702, 11003, 11297,
    11585, 11866, 12140, 12406, 12665, 12916, 13160, 13395, 13623, 13842, 14053, 14256, 14449, 14635, 14811, 14978,
    15137, 15286, 15426, 15557, 15679, 15791, 15893, 15986, 16069, 16143, 16207, 16261, 16305, 16340, 16364, 16379,
    16384, 16379, 16364, 16340, 16305, 16261, 16207, 16143, 16069, 15986, 15893, 15791, 15679, 15557, 15426, 15286,
    15137, 14978, 14811, 14635, 14449, 14256, 14053, 13842, 13623, 13395, 13160, 12916, 12665, 12406, 12140, 11866,
    11585, 11297, 11003, 10702, 10394, 10080, 9760, 9434, 9102, 8765, 8423, 8076, 7723, 7366, 7005, 6639,
    6270, 5897, 5520, 5139, 4756, 4370, 3981, 3590, 3196, 2801, 2404, 2006, 1606, 1205, 804, 402,
    0, -402, -804, -1205, -1606, -2006, -2404, -2801, -3196, -3590, -3981, -4370, -4756, -5139, -5520, -5897,
    -6270, -6639, -7005, -7366, -7723, -8076, -8423, -8765, -9102, -9434, -9760, -10080, -10394, -10702, -11003, -11297,
    -11585, -11866, -12140, -12406, -12665, -12916, -13160, -13395, -13623, -13842, -14053, -14256, -14449, -14635, -14811, -14978,
    -15137, -15286, -15426, -15557, -15679, -15791, -15893, -15986, -16069, -16143, -16207, -16261, -16305, -16340, -16364, -16379,
    -16384, -16379, -16364, -16340, -16305, -16261, -16207, -16143, -16069, -15986, -15893, -15791, -15679, -15557, -15426, -15286,
    -15137, -14978, -14811, -14635, -14449, -14256, -14053, -13842, -13623, -13395, -13160, -12916, -12665, -12406, -12140, -11866,
    -11585, -11297, -11003, -10702, -10394, -10080, -9760, -9434, -9102, -8765, -8423, -8076, -7723, -7366, -7005, -6639,
    -6270, -5897, -5520, -5139, -4756, -4370, -3981, -3590, -3196, -2801, -2404, -2006, -1606, -1205, -804, -402,
];

fn sin(i: u32) -> i32 {
    SIN[(i & 255) as usize]
}

fn cos(i: u32) -> i32 {
    SIN[((i + 64) & 255) as usize]
}

/// 256 colours round a loop: black, blue, white, yellow, back to black.
fn gradient() -> [u16; 256] {
    const STOPS: [(u32, u32, u32); 5] = [(0, 0, 0), (20, 60, 255), (255, 255, 255), (255, 210, 0), (0, 0, 0)];
    let mut g = [0u16; 256];
    for (i, px) in g.iter_mut().enumerate() {
        let seg = i / 64;
        let t = (i % 64) as u32;
        let (a, b) = (STOPS[seg], STOPS[seg + 1]);
        let mix = |p: u32, q: u32| (p * (64 - t) + q * t) / 64;
        let (r, gr, bl) = (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2));
        *px = ((r >> 3) << 11 | (gr >> 2) << 5 | (bl >> 3)) as u16;
    }
    g
}

/// Iterations before z escapes, from z0 = (zx, zy), at most MAX_ITER.
///
/// Hand-scheduled, because the schedule is the whole point and the
/// compiler does not keep it: all three products are issued back to
/// back at the top, so the core's two-cycle multiplier delivers each
/// one just as the shift that needs it comes up, and the bailout test
/// follows. Written in Rust in this order, LLVM sinks the cross product
/// below the branch again (it is dead on the exit path), and every
/// shift then stalls on its multiply: measured 18.2 cycles per
/// iteration that way against 15.3 for this. The cross product is wasted
/// on the exit iteration, one multiply per pixel.
#[inline(always)]
fn escape(zx: i32, zy: i32, cx: i32, cy: i32) -> u32 {
    let mut n: u32 = 0;
    unsafe {
        core::arch::asm!(
            "3:",
            "mul  {xx}, {zx}, {zx}",
            "mul  {yy}, {zy}, {zy}",
            "mul  {xy}, {zx}, {zy}",
            "srai {xx}, {xx}, 13",
            "srai {yy}, {yy}, 13",
            "add  {t}, {xx}, {yy}",
            "blt  {bail}, {t}, 4f",
            "srai {xy}, {xy}, 12",
            "sub  {zx}, {xx}, {yy}",
            "add  {zy}, {xy}, {cy}",
            "add  {zx}, {zx}, {cx}",
            "addi {n}, {n}, 1",
            "bne  {n}, {max}, 3b",
            "4:",
            zx = inout(reg) zx => _,
            zy = inout(reg) zy => _,
            n = inout(reg) n,
            cx = in(reg) cx,
            cy = in(reg) cy,
            bail = in(reg) BAILOUT,
            max = in(reg) MAX_ITER,
            xx = out(reg) _,
            yy = out(reg) _,
            xy = out(reg) _,
            t = out(reg) _,
            options(nomem, nostack),
        );
    }
    n
}

fn mcycle() -> u32 {
    let v: u32;
    unsafe { core::arch::asm!("csrr {}, mcycle", out(reg) v) };
    v
}

/// Where a frame's cycles went, and how much of it was computed.
#[derive(Default, Clone, Copy)]
struct Split {
    /// Working out tiles: escape loops, fills and mirroring.
    compute: u64,
    /// Waiting for the blitter to take the next upload.
    wait: u64,
    /// Pixels whose escape count was computed, not filled in.
    computed: u64,
    iters: u64,
}

/// Tiles of the top half are worked out in staging, 32 x 32 low-res
/// pixels at most, then uploaded scaled, twice: as they are, and
/// rotated 180 degrees into the bottom half. Two 2 KiB tile buffers, so
/// the CPU works on one while the blitter uploads the other; the
/// overlay's strip is the last 4 KiB.
const TILE: u32 = 32;
const TILE_BYTES: usize = (TILE * TILE * 2) as usize;
const OVERLAY_OFF: usize = 12 * 1024;
/// The frame-rate strip, drawn at 1x in staging and uploaded at 2x.
const OVERLAY_W: u32 = 128;
const OVERLAY_H: u32 = 16;

/// One frame's fixed inputs.
struct Scene<'a> {
    w: u32,
    h: u32,
    cx: i32,
    cy: i32,
    half: i32,
    palette: &'a [u16; MAX_ITER as usize + 1],
}

/// A tile being worked out: its low-res origin and size, and its pixels
/// in staging at a pitch of TILE.
struct Tile {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    px: *mut u16,
}

impl Tile {
    #[inline(always)]
    fn at(&self, x: u32, y: u32) -> *mut u16 {
        unsafe { self.px.add((y * TILE + x) as usize) }
    }
    #[inline(always)]
    fn get(&self, x: u32, y: u32) -> u16 {
        unsafe { self.at(x, y).read_volatile() }
    }
}

/// Compute one pixel of `t` and store its colour.
#[inline(always)]
fn compute(s: &Scene, t: &Tile, x: u32, y: u32, split: &mut Split) -> u16 {
    let gx = (t.x + x) as i32;
    let gy = (t.y + y) as i32;
    let zx = (2 * gx - (s.w as i32 - 1)) * s.half;
    let zy = (2 * gy - (s.h as i32 - 1)) * s.half;
    let k = escape(zx, zy, s.cx, s.cy);
    split.iters += k as u64;
    split.computed += 1;
    let c = s.palette[k as usize];
    unsafe { t.at(x, y).write_volatile(c) };
    c
}

/// Uniform rectangles of a tile, for the blitter to fill after the
/// tile's upload: tile-relative low-res origin and size, and colour.
///
/// Which way a uniform inside gets filled is a cost decision, measured:
/// in staging it is a CPU store per low-res pixel, 7 cycles; on the
/// blitter it is two fills (top and reflection) of ten register writes
/// each, during which the CPU waits for the blitter's previous work,
/// and which rewrite on screen pixels the tile's upload already wrote
/// once per scaled pixel. Only unscaled and large does the blitter win;
/// `min_area` is the low-res area from which it is used (u32::MAX:
/// never).
struct Fills {
    n: usize,
    min_area: u32,
    r: [(u8, u8, u8, u8, u16); 64],
}

/// Low-res area from which an unscaled uniform inside goes to the
/// blitter: about where 7 cycles a pixel overtakes two fills' setup.
const BLIT_FILL_MIN_AREA: u32 = 32;

/// Fill `t` with the set: every pixel computed (`exact`), or by
/// rectangle subdivision (Mariani-Silver), which computes a rectangle's
/// border and, when the border is one colour, leaves the inside to be
/// filled with it instead of computing it. Julia sets are connected, as are their
/// escape bands, so a uniform border usually means a uniform inside;
/// the exception is a filament thin enough to cross a rectangle without
/// touching its border, which `julia ... exact` shows the truth of.
fn work_tile(s: &Scene, t: &Tile, exact: bool, fills: &mut Fills, split: &mut Split) {
    if exact {
        for y in 0..t.h {
            for x in 0..t.w {
                compute(s, t, x, y, split);
            }
        }
        return;
    }
    let (w, h) = (t.w, t.h);
    // The tile's own border first; every rectangle below has its border
    // computed before it is looked at.
    for x in 0..w {
        compute(s, t, x, 0, split);
        if h > 1 {
            compute(s, t, x, h - 1, split);
        }
    }
    for y in 1..h.saturating_sub(1) {
        compute(s, t, 0, y, split);
        if w > 1 {
            compute(s, t, w - 1, y, split);
        }
    }
    // Rectangles by inclusive corners, border known, inside not.
    let mut stack = [(0u8, 0u8, 0u8, 0u8); 48];
    let mut sp = 0;
    stack[sp] = (0, 0, (w - 1) as u8, (h - 1) as u8);
    sp += 1;
    while sp > 0 {
        sp -= 1;
        let (x0, y0, x1, y1) = stack[sp];
        let (x0, y0, x1, y1) = (x0 as u32, y0 as u32, x1 as u32, y1 as u32);
        if x1 < x0 + 2 || y1 < y0 + 2 {
            continue; // no inside
        }
        let c = t.get(x0, y0);
        let uniform = (x0..=x1).all(|x| t.get(x, y0) == c && t.get(x, y1) == c)
            && (y0 + 1..y1).all(|y| t.get(x0, y) == c && t.get(x1, y) == c);
        if uniform {
            let area = (x1 - x0 - 1) * (y1 - y0 - 1);
            if area >= fills.min_area && fills.n < fills.r.len() {
                fills.r[fills.n] = ((x0 + 1) as u8, (y0 + 1) as u8, (x1 - x0 - 1) as u8, (y1 - y0 - 1) as u8, c);
                fills.n += 1;
            } else {
                // Small, scaled, or the list is full: fill it in staging.
                for y in y0 + 1..y1 {
                    for x in x0 + 1..x1 {
                        unsafe { t.at(x, y).write_volatile(c) };
                    }
                }
            }
            continue;
        }
        if x1 - x0 <= 3 || y1 - y0 <= 3 {
            // Too small to be worth splitting: compute the inside.
            for y in y0 + 1..y1 {
                for x in x0 + 1..x1 {
                    compute(s, t, x, y, split);
                }
            }
            continue;
        }
        // A cross through the middle: the borders of four quarters.
        let (mx, my) = ((x0 + x1) / 2, (y0 + y1) / 2);
        for x in x0 + 1..x1 {
            compute(s, t, x, my, split);
        }
        for y in y0 + 1..y1 {
            if y != my {
                compute(s, t, mx, y, split);
            }
        }
        for r in [(x0, y0, mx, my), (mx, y0, x1, my), (x0, my, mx, y1), (mx, my, x1, y1)] {
            stack[sp] = (r.0 as u8, r.1 as u8, r.2 as u8, r.3 as u8);
            sp += 1;
        }
    }
}

/// Render one frame computing every pixel, in bands of whole rows.
///
/// Bands, not tiles: a band is one upload where a row of tiles is
/// several, and with every pixel computed there is nothing for tiles to
/// buy. The CPU computes a band of the top half into staging, one store
/// a pixel; the blitter uploads it twice, as it is and rotated 180
/// degrees into the bottom half, while the CPU computes the next band
/// into the other buffer.
fn frame_bands(fb: *mut u16, s: &Scene, scale: u32, split: &mut Split) {
    use thyra_drivers::thyra_blitter::Rect16;
    /// Two band buffers in the 12 KiB before the overlay strip.
    const BAND_BYTES: usize = 6 * 1024;
    let pitch = gpu::WIDTH as usize * 2;
    let row_bytes = s.w as usize * 2;
    // At most an eighth of the half: with fewer, bigger bands the CPU
    // computes while the blitter has nothing yet and then waits while it
    // drains, and at scale 8 one band would be the whole half (measured:
    // 50 fps that way, against 57 with several).
    let band = ((BAND_BYTES / row_bytes) as u32).min(s.h / 16).max(1);
    let stage = board::STAGING.base;
    let mut buf = 0;
    let mut y = 0;
    while y < s.h / 2 {
        let n = band.min(s.h / 2 - y);
        let px = (stage + buf * BAND_BYTES) as *mut u16;
        let t0 = mcycle();
        for i in 0..n {
            let zy = (2 * (y + i) as i32 - (s.h as i32 - 1)) * s.half;
            let row = unsafe { px.add((i * s.w) as usize) };
            for x in 0..s.w {
                let zx = (2 * x as i32 - (s.w as i32 - 1)) * s.half;
                let k = escape(zx, zy, s.cx, s.cy);
                split.iters += k as u64;
                unsafe { row.add(x as usize).write_volatile(s.palette[k as usize]) };
            }
        }
        split.computed += (n * s.w) as u64;
        let t1 = mcycle();
        gpu::with_blitter(|bl| {
            let src = Rect16 { addr: px as usize, pitch: row_bytes };
            bl.upload_start(
                Rect16 { addr: fb as usize + (y * scale) as usize * pitch, pitch },
                src, gpu::WIDTH, n * scale, scale, scale,
            );
            // Rows y..y+n reflected: rows h-y-n..h-y, each reversed.
            bl.upload_rotated_start(
                Rect16 { addr: fb as usize + ((s.h - y - n) * scale) as usize * pitch, pitch },
                src, gpu::WIDTH, n * scale, scale, scale,
            );
        });
        let t2 = mcycle();
        split.compute += t1.wrapping_sub(t0) as u64;
        split.wait += t2.wrapping_sub(t1) as u64;
        buf ^= 1;
        y += n;
    }
    let t3 = mcycle();
    gpu::with_blitter(|bl| bl.wait());
    split.wait += mcycle().wrapping_sub(t3) as u64;
}

/// Render one frame by rectangle subdivision, in tiles.
///
/// The CPU never stores into DRAM. The top half is cut into tiles, each
/// worked out in the staging SRAM along with its point reflection
/// through the centre (the same pixels read backwards, which is where
/// they land in the bottom half); the blitter uploads both scaled up to
/// the screen while the CPU works on the next tile in the other buffer.
fn frame_tiles(fb: *mut u16, s: &Scene, scale: u32, split: &mut Split) {
    use thyra_drivers::thyra_blitter::Rect16;
    let pitch = gpu::WIDTH as usize * 2;
    let tpitch = TILE as usize * 2;
    let stage = board::STAGING.base;
    let mut buf = 0;
    for ty in (0..s.h / 2).step_by(TILE as usize) {
        for tx in (0..s.w).step_by(TILE as usize) {
            let base = stage + buf * TILE_BYTES;
            let t = Tile {
                x: tx,
                y: ty,
                w: TILE.min(s.w - tx),
                h: TILE.min(s.h / 2 - ty),
                px: base as *mut u16,
            };
            let mut fills = Fills {
                n: 0,
                min_area: if scale == 1 { BLIT_FILL_MIN_AREA } else { u32::MAX },
                r: [(0, 0, 0, 0, 0); 64],
            };
            let t0 = mcycle();
            work_tile(s, &t, false, &mut fills, split);
            let t1 = mcycle();
            // The mirrored tile's place: as far from the bottom-right
            // corner as this one is from the top-left.
            let (mx, my) = (s.w - tx - t.w, s.h - ty - t.h);
            let at = |x: u32, y: u32| fb as usize + (y * scale) as usize * pitch + (x * scale) as usize * 2;
            gpu::with_blitter(|bl| {
                let src = Rect16 { addr: base, pitch: tpitch };
                bl.upload_start(Rect16 { addr: at(tx, ty), pitch }, src, t.w * scale, t.h * scale, scale, scale);
                // The reflection is the same pixels walked backwards.
                bl.upload_rotated_start(Rect16 { addr: at(mx, my), pitch }, src, t.w * scale, t.h * scale, scale, scale);
                // Then the uniform insides, over what staging held there,
                // in both places.
                for &(fx, fy, fw, fh, c) in &fills.r[..fills.n] {
                    let (gx, gy, fw, fh) = (tx + fx as u32, ty + fy as u32, fw as u32, fh as u32);
                    let (rx, ry) = (s.w - gx - fw, s.h - gy - fh);
                    bl.fill_start(Rect16 { addr: at(gx, gy), pitch }, fw * scale, fh * scale, c);
                    bl.fill_start(Rect16 { addr: at(rx, ry), pitch }, fw * scale, fh * scale, c);
                }
            });
            let t2 = mcycle();
            split.compute += t1.wrapping_sub(t0) as u64;
            split.wait += t2.wrapping_sub(t1) as u64;
            buf ^= 1;
        }
    }
    let t3 = mcycle();
    gpu::with_blitter(|bl| bl.wait());
    split.wait += mcycle().wrapping_sub(t3) as u64;
}

/// The frame rate, in tenths, as "12.3".
struct Tenths(u32);

impl core::fmt::Display for Tenths {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}.{}", self.0 / 10, self.0 % 10)
    }
}

/// Draw `text` into the overlay strip in staging, a CPU store a cycle,
/// and upload it to the top-left corner at twice the size.
fn overlay(text: &str) {
    use thyra_drivers::thyra_blitter::Rect16;
    let strip = board::STAGING.base + OVERLAY_OFF;
    // SAFETY: the last 4 KiB of staging are the overlay's alone.
    let mut s = unsafe { thyra_gui::Rgb565Fb::new(strip as *mut u16, OVERLAY_W, OVERLAY_H) };
    gpu::with_blitter(|b| b.wait()); // the last upload may still be reading it
    s.fill_rect(Rect::new(0, 0, OVERLAY_W, OVERLAY_H), Color(0x0000));
    thyra_gui::draw_text(&mut s, 4, 4, text, Color(0xffe0), 1);
    gpu::with_blitter(|b| {
        b.upload_start(
            Rect16 { addr: gpu::surface().base_addr() + 8 * gpu::WIDTH as usize * 2 + 16, pitch: gpu::WIDTH as usize * 2 },
            Rect16 { addr: strip, pitch: OVERLAY_W as usize * 2 },
            OVERLAY_W * 2, OVERLAY_H * 2, 2, 2,
        )
    });
}

pub fn run(scale: u32, frames: u32, exact: bool) {
    let (w, h) = (gpu::WIDTH / scale, gpu::HEIGHT / scale);
    let hz = match thyra_kernel::measure_cpu_hz() {
        0 => 50_000_000,
        h => h,
    };
    gpu::scanout(true);
    let screen = gpu::surface();
    let fb = screen.base_addr() as *mut u16;
    let grad = gradient();
    while thyra_kernel::console::stdin_try_read().is_some() {}
    kprintln!(
        "julia: {w}x{h}, drawn {scale}x{scale}, {MAX_ITER} iterations max, {}; {}",
        if exact { "every pixel computed" } else { "rectangle subdivision" },
        if frames == 0 { "any key stops" } else { "fixed frame count" }
    );

    let (mut done, mut total_cyc) = (0u32, 0u64);
    let mut phase = 0u32;
    let mut fps10 = 0u32;
    let mut split = Split::default();
    loop {
        // Palette for this frame: the gradient, shifted along with c,
        // stretched so 48 iterations travel most of the loop; the set
        // itself (no escape) is black.
        let mut palette = [0u16; MAX_ITER as usize + 1];
        for (i, p) in palette.iter_mut().take(MAX_ITER as usize).enumerate() {
            *p = grad[((i as u32 * 5 + phase * 2) & 255) as usize];
        }

        let scene = Scene {
            w,
            h,
            cx: (C_RADIUS * cos(phase)) >> 14,
            cy: (C_RADIUS * sin(phase)) >> 14,
            // Half the pixel pitch in Q13, so a coordinate is
            // (2x - (w-1)) * half: centred on the origin exactly, which
            // is what makes the symmetry hold. 3.2 units across.
            half: (26214 / (2 * w)) as i32,
            palette: &palette,
        };
        let t0 = mcycle();
        let (it0, px0) = (split.iters, split.computed);
        if exact {
            frame_bands(fb, &scene, scale, &mut split);
        } else {
            frame_tiles(fb, &scene, scale, &mut split);
        }
        let (iters, computed) = (split.iters - it0, split.computed - px0);
        let mut label = Label::new();
        {
            use core::fmt::Write;
            let _ = write!(label, "{} fps  {}x{}", Tenths(fps10), w, h);
        }
        overlay(label.as_str());
        let cyc = mcycle().wrapping_sub(t0);

        fps10 = (hz as u64 * 10 / cyc.max(1) as u64) as u32;
        done += 1;
        total_cyc += cyc as u64;
        if done % 10 == 0 {
            kprintln!(
                "  frame {done}: {} fps, {}% of pixels computed",
                Tenths(fps10),
                computed * 100 / (w as u64 * h as u64),
            );
            let _ = iters;
        }
        phase = phase.wrapping_add(1);
        if (frames != 0 && done >= frames) || thyra_kernel::console::stdin_try_read().is_some() {
            break;
        }
    }
    let secs10 = (total_cyc * 10 / hz as u64).max(1);
    let pixels = done as u64 * w as u64 * h as u64;
    kprintln!(
        "julia: {done} frames in {} s: {} fps average, {} Miter/s",
        Tenths(secs10 as u32),
        Tenths((done as u64 * 100 / secs10) as u32),
        Tenths((split.iters * hz as u64 / total_cyc.max(1) / 100_000) as u32),
    );
    let pct = |c: u64| (c * 100 / total_cyc.max(1)) as u32;
    let other = total_cyc.saturating_sub(split.compute + split.wait);
    kprintln!(
        "  time: compute {}%  blitter wait {}%  other {}%;  {}% of pixels computed, {} iterations each",
        pct(split.compute), pct(split.wait), pct(other),
        split.computed * 100 / pixels.max(1),
        Tenths((split.iters * 10 / split.computed.max(1)) as u32),
    );
    kprintln!(
        "  compute: {} cycles per computed iteration (fills and mirroring included)",
        Tenths((split.compute * 10 / split.iters.max(1)) as u32),
    );
}

/// A small fixed-size text buffer, with no allocator.
struct Label {
    buf: [u8; 48],
    len: usize,
}

impl Label {
    fn new() -> Self {
        Label { buf: [0; 48], len: 0 }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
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

thyra_cmd::command!("julia", "julia [scale 1|2|4|8] [frames] [exact|subdiv]: animated Julia set on HDMI, with fps", |args| {
    let words = || args.split_whitespace();
    let force_exact = words().any(|t| t == "exact");
    let force_subdiv = words().any(|t| t == "subdiv");
    let mut it = words().filter(|t| *t != "exact" && *t != "subdiv").map(|t| t.parse::<u32>());
    let scale = match it.next() {
        None => 2,
        Some(Ok(s @ (1 | 2 | 4 | 8))) => s,
        _ => return kprintln!("usage: julia [scale 1|2|4|8] [frames] [exact|subdiv]"),
    };
    let frames = match it.next() {
        None => 0,
        Some(Ok(n)) => n,
        _ => return kprintln!("usage: julia [scale 1|2|4|8] [frames] [exact|subdiv]"),
    };
    // Whichever measured faster at this scale (L2 and 8 KiB caches):
    // subdivision at 640x480 (7.2 fps against 4.4) and 320x240 (22.2
    // against 15.3); every pixel at 160x120 (42.8 against 40.0) and
    // 80x60, where there are too few pixels for its bookkeeping to pay.
    // Without the L2 and with 4 KiB caches the same code measured
    // anywhere from 3.8 to 5.0 fps at full resolution depending on where
    // the linker put it: its hot paths fought over cache lines.
    let exact = if force_exact { true } else if force_subdiv { false } else { scale > 2 };
    run(scale, frames, exact);
});
