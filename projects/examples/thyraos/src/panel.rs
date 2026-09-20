//! The DISCO's panel: its memory, its bring-up, and the band display
//! that is this board's whole interface when no console is attached.
//!
//! Separate from the silicon bench in `shell.rs` because the two images
//! that want a panel are not the same image. The bench is an example;
//! this is in every build of this board, and the 200 KB font can only
//! be in the bank once.

#![allow(clippy::needless_range_loop)]

use board_current as board;
use core::sync::atomic::{AtomicBool, Ordering};
use thyra_drivers::stm32h7::{dma2d, fmc, gpio, i2c, ltdc};
use thyra_gui::text::TextRenderer;
use thyra_kernel::prelude::*;

/// Bytes between the two framebuffers in the SDRAM aperture.
pub(crate) const FB_SLOT: usize = 0x4_0000;

/// IBM Plex Sans Regular (OFL 1.1; see NOTICE and gui/assets/OFL.txt).
/// 200 KB of flash buys real typography, once for every command that
/// draws.
pub(crate) static PLEX: &[u8] = include_bytes!("../../../../os/gui/assets/IBMPlexSans-Regular.ttf");
/// The glyph cache's pristine image, kept in flash; the live copy works
/// out of GUI_SRAM (AXI): too big for a stack, and DTCM could no longer
/// afford it as a static once the shell stack grew for the filesystem
/// write paths. Seeded once, by whichever drawer runs first.
pub(crate) static RENDERER_INIT: TextRenderer = TextRenderer::new();
const _: () = assert!(core::mem::size_of::<TextRenderer>() <= 0x10000);
pub(crate) static SEEDED: AtomicBool = AtomicBool::new(false);

/// DMA2D as the library framebuffer's fill hook: called once per
/// rectangle, so its debug-build home costs nothing.
pub(crate) fn dma2d_fill(dst: usize, pitch_px: u32, w: u32, h: u32, c: u16) -> bool {
    dma2d::fill_rgb565(dst, pitch_px, w, h, c)
}


pub(crate) fn sdram_up() {
    static UP: AtomicBool = AtomicBool::new(false);
    if !UP.swap(true, Ordering::AcqRel) {
        // >= 100 us of device power-up: one tick is 10 ms, plenty.
        fmc::init_sdram_bank2(&board::SDRAM_PINS, || thyra_kernel::sched::sleep(1));
        kprintln!(
            "sdram: bank 2 up, {} MB at {:#x} (MT48LC4M32B2, 16-bit, SDCLK 100 MHz)",
            board::SDRAM.len >> 20,
            board::SDRAM.base
        );
    }
}

/// SDRAM + panel up once; returns the front framebuffer address,
/// or None if the pixel PLL never locked.
pub(crate) fn lcd_up() -> Option<usize> {
    static UP: AtomicBool = AtomicBool::new(false);
    sdram_up();
    let fb = board::SDRAM.base;
    let (w, h) = (board::LCD_WIDTH, board::LCD_HEIGHT);
    if !UP.swap(true, Ordering::AcqRel) {
        let t = ltdc::Timings {
            width: w,
            height: h,
            hsync: board::LCD_HSYNC,
            hbp: board::LCD_HBP,
            hfp: board::LCD_HFP,
            vsync: board::LCD_VSYNC,
            vbp: board::LCD_VBP,
            vfp: board::LCD_VFP,
        };
        // Blank the framebuffer BEFORE scan-out starts, or one
        // frame of SDRAM power-up noise flashes on the glass.
        for i in 0..(w * h) as usize {
            unsafe { (fb as *mut u16).add(i).write_volatile(0) };
        }
        if !ltdc::init_rgb565(&board::LTDC_PINS, board::LCD_DISP, &t, fb) {
            UP.store(false, Ordering::Release);
            return None;
        }
    }
    Some(fb)
}

/// Route I2C4's pins and clock once; every user shares the bus.
pub(crate) fn i2c4_up() -> i2c::I2c {
    static ROUTED: AtomicBool = AtomicBool::new(false);
    if !ROUTED.swap(true, Ordering::AcqRel) {
        let scl = gpio::Pin::from_ref(board::I2C4_SCL);
        scl.open_drain();
        scl.into_alternate(board::I2C4_SCL.af);
        let sda = gpio::Pin::from_ref(board::I2C4_SDA);
        sda.open_drain();
        sda.into_alternate(board::I2C4_SDA.af);
        thyra_drivers::stm32h7::rcc::enable(thyra_drivers::stm32h7::rcc::APB4ENR, 7);
    }
    i2c::I2c::new(&board::I2C4, i2c::timing_100khz_at_100mhz())
}


#[cfg(feature = "s2lp-bench")]
// The band, on the panel, for finding a transmitter that is in the
// room rather than on the bench. The console's `scan` prints one
// sweep of sixty-four characters; this holds the peak of every
// sweep, so a burst that happened while you were looking at the car
// instead of the screen is still there afterwards.
//
// A task rather than a command, because the panel is the whole
// interface where this is used: the board is on a passenger seat
// with a power bank and no console to type into.
//
// Its own task, on its own stack, so the console keeps working
// while the panel does: the two are independent, and a board you
// can still type at is a board you can still debug. The stack is
// 24 KiB, which is what the TTF rasterizer and `core::fmt` want
// together and is more than the ~7 KiB DTCM has left, so it is
// placed in the AXI SRAM window the linker script carves out.
#[link_section = ".axi_bss"]
#[cfg(feature = "s2lp-bench")]
pub(crate) static HUNT_TASK: thyra_kernel::task::Task<32768> = thyra_kernel::task::Task::new();

/// Write one capture to the root volume as its own file, and return
/// the name it landed under.
///
/// A file per capture rather than one appended log: FAT has no append
/// here, an appended file would mean read-modify-write of the whole
/// thing every time, and a board powered from a car's USB port loses
/// its supply the moment the trip ends. Each `write_all` is committed
/// on its own, so an unplug can cost the capture in flight and nothing
/// that was already saved.
#[cfg(feature = "s2lp-bench")]
pub(crate) fn save_capture(text: &str) -> Option<[u8; 16]> {
    use core::sync::atomic::AtomicU32;
    // Where to start looking for a free name. Kept across captures so
    // a session does not rescan from 1 every time.
    static NEXT: AtomicU32 = AtomicU32::new(1);

    for _ in 0..200 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        if n > 9999 {
            return None;
        }
        // 8.3, because the root here is FAT16.
        let mut name = [0u8; 16];
        let mut w = NameBuf(&mut name, 0);
        use core::fmt::Write;
        let _ = write!(w, "/HUNT{n:04}.TXT");
        let len = w.1;
        let path = core::str::from_utf8(&name[..len]).ok()?;

        // Taken already means an earlier session used it; step on.
        let taken = thyra_platform::mounts::with_volume(path, |vol, rel| {
            vol.read_with(rel, |_| false).is_ok()
        })
        .unwrap_or(false);
        if taken {
            continue;
        }
        let wrote = thyra_platform::mounts::with_volume(path, |vol, rel| {
            vol.write_all(rel, text.as_bytes())
        });
        return match wrote {
            Ok(Ok(_)) => Some(name),
            Ok(Err(e)) => {
                kprintln!("hunt: {path} would not write ({e:?})");
                None
            }
            Err(e) => {
                kprintln!("hunt: no volume for {path} ({e})");
                None
            }
        };
    }
    None
}

/// A path built on the stack, for a filesystem that wants `&str`.
#[cfg(feature = "s2lp-bench")]
struct NameBuf<'a>(&'a mut [u8; 16], usize);

#[cfg(feature = "s2lp-bench")]
impl core::fmt::Write for NameBuf<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            if self.1 < self.0.len() {
                self.0[self.1] = b;
                self.1 += 1;
            }
        }
        Ok(())
    }
}

#[cfg(feature = "s2lp-bench")]
/// Park on one channel, wait for a carrier, and render what it
/// sounded like into `out`.
///
/// The signal has to be on the air while this runs: nothing here
/// re-examines the sweep, the radio listens again.
pub(crate) fn analyze_into(
    r: &mut crate::s2lp_bench::Radio,
    base_hz: u32,
    chnum: u8,
    out: &mut [crate::s2lp_bench::Line],
    n: &mut usize,
) {
    use crate::s2lp_bench as sn;
    let mut put = |s: &str, out: &mut [sn::Line], n: &mut usize| {
        if *n < out.len() {
            out[*n] = sn::Line::new();
            let _ = core::fmt::Write::write_str(&mut out[*n], s);
            *n += 1;
        }
    };
    *n = 0;
    if sn::listen_on(r, base_hz, chnum).is_none() {
        return put("cannot receive there", out, n);
    }
    let Some(floor) = sn::measure_floor(r) else {
        return put("RSSI never settled", out, n);
    };
    let trigger = floor + sn::SNIFF_MARGIN;
    let mut head = sn::Line::new();
    let peak = match sn::wait_carrier(r, trigger, 10 * timer::TICK_HZ as u32) {
        Ok(p) => p,
        Err(p) => {
            use core::fmt::Write;
            let _ = write!(head, "silent: {p} dBm, wanted {trigger}");
            out[0] = head;
            *n = 1;
            return;
        }
    };
    let mut buf = [0u8; 128];
    let got = sn::capture(r, &mut buf);

    // One blob, written three ways: to the panel for whoever is
    // looking, to the console for whoever has a laptop, and to the
    // root volume for the far commoner case of nobody being able to
    // read either at the time.
    let mut doc = Doc::new();
    {
        use core::fmt::Write;
        let hz = base_hz;
        let _ = write!(
            doc,
            "hunt {}.{:03} MHz ch {chnum}\ntick {}\npeak {peak} dBm, floor {floor} dBm\n{} us per sample, {got} bytes\n",
            hz / 1_000_000,
            hz % 1_000_000 / 1000,
            timer::ticks(),
            sn::SNIFF_US
        );
        let _ = write!(head, "{peak} dBm, {}us/sample", sn::SNIFF_US);
    }
    out[0] = head;
    *n = 1;
    let lines = out.len();
    let mut idx = 1usize;
    kprintln!("hunt: {}.{:03} MHz ch {chnum}, peak {peak} dBm", base_hz / 1_000_000, base_hz % 1_000_000 / 1000);
    // Every run to the file and the console; only the first few fit
    // under the chart.
    let printed = sn::runs(&buf[..got], 512, |l| {
        use core::fmt::Write;
        let _ = writeln!(doc, "{l}");
        kprintln!("hunt: {l}");
        if idx < lines {
            out[idx] = sn::Line::new();
            let _ = core::fmt::Write::write_str(&mut out[idx], l);
            idx += 1;
        }
    });
    *n = idx;
    if printed == 0 {
        put("steady tone, not a code", out, n);
        use core::fmt::Write;
        let _ = writeln!(doc, "carrier never changed state: a steady tone, not a code");
    }
    match save_capture(doc.as_str()) {
        Some(name) => {
            let name = core::str::from_utf8(&name).unwrap_or("?");
            let name = name.trim_end_matches('\0');
            kprintln!("hunt: saved {name}");
            if *n < out.len() {
                out[*n] = sn::Line::new();
                let _ = core::fmt::Write::write_str(&mut out[*n], "saved ");
                let _ = core::fmt::Write::write_str(&mut out[*n], name);
                *n += 1;
            }
        }
        None => put("NOT SAVED", out, n),
    }
}

/// One capture's worth of text, on the stack, on its way to a file.
///
/// Sized for the whole thing rather than what fits under the chart:
/// the panel shows the first few runs, the file keeps every one.
#[cfg(feature = "s2lp-bench")]
pub(crate) struct Doc(pub [u8; 4096], pub usize);

#[cfg(feature = "s2lp-bench")]
impl Doc {
    pub(crate) fn new() -> Self {
        Doc([0; 4096], 0)
    }
    pub(crate) fn as_str(&self) -> &str {
        core::str::from_utf8(&self.0[..self.1]).unwrap_or("")
    }
}

#[cfg(feature = "s2lp-bench")]
impl core::fmt::Write for Doc {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            if self.1 < self.0.len() {
                self.0[self.1] = b;
                self.1 += 1;
            }
        }
        Ok(())
    }
}

#[cfg(feature = "s2lp-bench")]
/// Start the panel, once, at boot.
pub(crate) fn spawn_hunt() {
    if HUNT_TASK.spawn("hunt", 2, hunt_ui).is_err() {
        kprintln!("hunt: no thread slot");
    }
}

#[cfg(feature = "s2lp-bench")]
pub(crate) fn hunt_ui() {
    use thyra_drivers::ft5336;
    use thyra_gui::ttf::Font;
    use thyra_gui::{ui, Color, Rect};

    fn dma2d_fill(dst: usize, pitch_px: u32, w: u32, h: u32, c: u16) -> bool {
        dma2d::fill_rgb565(dst, pitch_px, w, h, c)
    }

    /// A line's worth of formatting, on the stack.
    struct HuntBuf([u8; 48], usize);
    impl core::fmt::Write for HuntBuf {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            for &b in s.as_bytes() {
                if self.1 < self.0.len() {
                    self.0[self.1] = b;
                    self.1 += 1;
                }
            }
            Ok(())
        }
    }
    impl HuntBuf {
        fn as_str(&self) -> &str {
            core::str::from_utf8(&self.0[..self.1]).unwrap_or("")
        }
    }

    /// The two bands worth looking in: what a remote in this part
    /// of the world uses, and what the board itself transmits in.
    const BANDS: [(u32, &str); 2] = [(433_050_000, "433"), (868_000_000, "868")];

    let Some(front) = lcd_up() else {
        return kprintln!("hunt: display init failed");
    };
    let Some(font) = Font::parse(PLEX) else {
        return kprintln!("hunt: embedded font failed to parse");
    };
    let (w, h) = (board::LCD_WIDTH, board::LCD_HEIGHT);
    let mut bus = i2c4_up();
    if !matches!(ft5336::probe(&mut bus), Ok(true)) {
        return kprintln!("hunt: no touch controller");
    }

    let theme = ui::Theme::carbon_light();
    // The run/hold control, in Carbon's Red 60 and Red 80: the one
    // button here that changes what the radio is doing, rather
    // than what the chart shows.
    let red = ui::Theme {
        button: Color::rgb(0xDA, 0x1E, 0x28),
        pressed: Color::rgb(0x75, 0x0E, 0x13),
        ..ui::Theme::carbon_light()
    };
    const TRACE: Color = Color::rgb(0x11, 0x92, 0xE8); // Carbon cyan 50
    const HOLD: Color = Color::rgb(0x69, 0x29, 0xC4); // Carbon purple 70
    const SELECTED: Color = Color::rgb(0xDA, 0x1E, 0x28); // Carbon red 60
    let mut state = ui::UiState::new();
    // SAFETY: GUI_SRAM is the renderer's dedicated region (board
    // tree), and this is the only task that draws.
    let renderer = unsafe {
        let p = board::GUI_SRAM.base as *mut TextRenderer;
        if !SEEDED.swap(true, Ordering::AcqRel) {
            core::ptr::copy_nonoverlapping(&RENDERER_INIT, p, 1);
        }
        &mut *p
    };
    let mut pts = [ft5336::Point::default(); ft5336::MAX_TOUCH];

    const N: usize = thyra_homelink::SCAN_CHANNELS;
    /// What an unread channel reads as: below the part's own floor,
    /// so it never wins a peak and draws no bar.
    const FLOOR: i32 = -140;
    /// The chart's span. The bottom is under the quietest floor
    /// measured on either band (-127 at 868, where the balun is
    /// out of its range); the top is above a remote held against
    /// the antenna, which read -27 dBm.
    const FLOOR_DBM: i32 = -130;
    const CEIL_DBM: i32 = -30;
    let mut live = [FLOOR; N];
    let mut hold = [FLOOR; N];
    let mut band = 0usize;
    // Channels per frame. A channel dwells one tick, so eight is
    // 80 ms of sweep against a panel that flips every 16: the UI
    // stays in hand while a whole sweep takes 640 ms.
    const PER_FRAME: usize = 8;
    let mut ch = 0usize;

    // The radio is held only while sweeping. STOP puts it back in
    // shutdown and drops it, which is what makes the console's own
    // `radio` and `scan` usable without two owners driving one
    // bus; START claims it again.
    let mut radio: Option<_> = None;
    let mut step = 0u32;
    let mut running = false;
    /// How many run-length lines fit under the chart.
    const DUMP_LINES: usize = 6;
    let mut dump_text: [crate::s2lp_bench::Line; DUMP_LINES] =
        core::array::from_fn(|_| crate::s2lp_bench::Line::new());
    let mut dump_lines = 0usize;
    // Channels worth parking on, strongest first, at most one per
    // run of adjacent channels: the filter is 26.9 kHz against a
    // 27.5 kHz step, so one transmitter lights several neighbours
    // and ungrouped peaks would be the same signal several times.
    let mut candidates: [usize; 8] = [0; 8];
    let mut n_candidates = 0usize;
    let mut sel = 0usize;
    let mut analyze: Option<usize> = None;
    let mut b1_was = false;
    let mut button = board::take_button(0);
    // Sweeps, not frames: the panel redraws whether or not the
    // radio is doing anything, and a number that climbs while the
    // capture is stopped says the wrong thing.
    let mut sweeps = 0u32;

    // SAFETY: the framebuffer slots at the base of the SDRAM
    // aperture belong to the display path alone.
    let mut drawing =
        unsafe { thyra_gui::Rgb565Fb::new((front + FB_SLOT) as *mut u16, w, h) };
    drawing.accel_fill = Some(dma2d_fill);
    let mut shown = front;

    loop {
        // One slice of the sweep per frame, so the panel keeps up.
        if running {
            if let Some(r) = radio.as_mut() {
                for _ in 0..PER_FRAME {
                    let dbm = thyra_homelink::scan_channel(r, ch as u8)
                        .map(|v| v as i32)
                        .unwrap_or(FLOOR);
                    live[ch] = dbm;
                    if dbm > hold[ch] {
                        hold[ch] = dbm;
                    }
                    ch = (ch + 1) % N;
                    if ch == 0 {
                        sweeps = sweeps.wrapping_add(1);
                    }
                }
            }
        } else {
            // Nothing to wait on but the panel; without this the
            // stopped loop spins the core for no picture change.
            sched::sleep(2);
        }

        let touch = match ft5336::touches(&mut bus, &mut pts) {
            Ok(n) if n > 0 => {
                let (mut x, mut y) = (pts[0].x as i32, pts[0].y as i32);
                if board::TOUCH_SWAP_XY != 0 {
                    core::mem::swap(&mut x, &mut y);
                }
                if board::TOUCH_FLIP_X != 0 {
                    x = w as i32 - 1 - x;
                }
                if board::TOUCH_FLIP_Y != 0 {
                    y = h as i32 - 1 - y;
                }
                Some((x, y))
            }
            Ok(_) => None,
            Err(e) => {
                kprintln!("hunt: touch bus error {e:?}");
                None
            }
        };

        // Candidates: runs of adjacent channels the hold trace puts
        // well above the quietest channel on the band, reduced to
        // the strongest channel of each run.
        {
            let quiet = hold.iter().copied().filter(|&v| v > FLOOR).min().unwrap_or(FLOOR);
            let thresh = quiet + 12;
            n_candidates = 0;
            let mut i = 0usize;
            while i < N && n_candidates < candidates.len() {
                if hold[i] < thresh {
                    i += 1;
                    continue;
                }
                let mut best = i;
                while i < N && hold[i] >= thresh {
                    if hold[i] > hold[best] {
                        best = i;
                    }
                    i += 1;
                }
                candidates[n_candidates] = best;
                n_candidates += 1;
            }
            if sel >= n_candidates {
                sel = 0;
            }
        }
        // B1 steps through them. The board tree knows this one is
        // high while pressed, the opposite of the L053's, so the
        // edge is taken from `is_pressed` rather than a raw level.
        let b1 = button.as_ref().is_some_and(|b| b.is_pressed());
        if b1 && !b1_was && n_candidates > 0 {
            sel = (sel + 1) % n_candidates;
        }
        b1_was = b1;

        // The peak of the held trace, which is the reading the
        // whole screen exists to show.
        let mut peak_ch = 0usize;
        for (i, &v) in hold.iter().enumerate() {
            if v > hold[peak_ch] {
                peak_ch = i;
            }
        }
        let peak_hz = BANDS[band].0 + step * peak_ch as u32;
        let peak_dbm = hold[peak_ch];

        let mut f = state.frame_with_font(&mut drawing, touch, renderer, font);
        f.surf.fill_rect(Rect::new(0, 0, w, h), theme.background);
        f.label(12, 6, "Band", 24, theme.accent);
        {
            use core::fmt::Write;
            let mut b = HuntBuf([0; 48], 0);
            if step == 0 {
                let _ = write!(b, "stopped");
            } else {
                let _ = write!(
                    b,
                    "peak {}.{:03} MHz  {} dBm",
                    peak_hz / 1_000_000,
                    peak_hz % 1_000_000 / 1000,
                    peak_dbm
                );
            }
            f.label(96, 12, b.as_str(), 16, theme.text);
        }

        // Bars are the live reading, the notch across each is what
        // that channel has peaked at. The scale is fixed, so a
        // bar's height means the same thing from one sweep to the
        // next and a quiet band looks quiet.
        const CHART: Rect = Rect::new(12, 40, 344, 90);
        f.bar_chart(
            CHART,
            &live[..],
            Some(&hold[..]),
            (FLOOR_DBM, CEIL_DBM),
            (TRACE, HOLD),
            &theme,
        );
        // The selected candidate, marked on the channel it sits on
        // so the button and the chart agree about which peak is
        // being talked about.
        if let Some(&c) = candidates.get(sel) {
            let x = CHART.x + 2 + (c as i64 * (CHART.w as i64 - 4) / N as i64) as i32;
            f.surf.fill_rect(Rect::new(x, CHART.y + 1, 2, 6), SELECTED);
        }

        // What the last ANALYZE heard, under the chart.
        let dump = Rect::new(12, 136, 344, 90);
        f.surf.fill_rect(dump, theme.field);
        for i in 0..dump_lines {
            f.label(
                dump.x + 4,
                dump.y + 4 + 14 * i as i32,
                dump_text[i].as_str(),
                13,
                theme.text,
            );
        }

        let mut want_band = band;
        // The button offers where it goes, not where you are: the
        // chart and the footer already say which band is showing.
        let other = (band + 1) % BANDS.len();
        if f.button(Rect::new(368, 40, 100, 36), BANDS[other].1, &theme) {
            want_band = other;
        }
        // Greyed while the sweep owns the radio: analysing means
        // parking on one channel, which is the opposite of sweeping.
        if running {
            f.surf.fill_rect(Rect::new(368, 88, 100, 36), theme.selected);
            f.label(378, 98, "ANALYZE", 14, theme.outline);
        } else if f.button(Rect::new(368, 88, 100, 36), "ANALYZE", &theme) {
            analyze = candidates.get(sel).copied();
        }
        if f.button(Rect::new(368, 136, 100, 36), "CLEAR", &theme) {
            hold = [FLOOR; N];
            dump_lines = 0;
            sel = 0;
        }
        if f.button(
            Rect::new(368, 184, 100, 36),
            if running { "STOP" } else { "START" },
            &red,
        ) {
            running = !running;
        }

        // The one instruction that decides whether a trip works:
        // a sweep is 640 ms, so a tapped remote can fall between
        // the channels being dwelt on. A held one cannot.
        {
            use core::fmt::Write;
            let mut b = HuntBuf([0; 48], 0);
            let sel_hz = candidates.get(sel).map(|&c| BANDS[band].0 + step * c as u32);
            match (n_candidates, sel_hz) {
                (0, _) | (_, None) => {
                    let _ = write!(
                        b,
                        "{} | {} | sweeps {sweeps} | no candidate",
                        BANDS[band].1,
                        if running { "running" } else { "stopped" }
                    );
                }
                (n, Some(hz)) => {
                    let _ = write!(
                        b,
                        "{} of {n}: {}.{:03} MHz | B1 next | hold the remote during ANALYZE",
                        sel + 1,
                        hz / 1_000_000,
                        hz % 1_000_000 / 1000
                    );
                }
            }
            f.label(12, 250, b.as_str(), 13, theme.text);
        }

        let drawn = drawing.base_addr();
        ltdc::set_framebuffer(drawn);
        ltdc::wait_flip(sched::yield_now);
        // SAFETY: `shown` is the other slot, now provably off-screen.
        unsafe { drawing.set_base(shown as *mut u16) };
        shown = drawn;

        // ANALYZE parks on one channel and waits, which takes
        // seconds: run it after the frame is on the panel, so the
        // line that says so is what the screen is showing while it
        // happens.
        if let Some(chnum) = analyze.take() {
            dump_lines = 0;
            dump_text[0] = crate::s2lp_bench::Line::new();
            let _ = core::fmt::Write::write_str(&mut dump_text[0], "listening...");
            dump_lines = 1;
            let mut owned = radio.take();
            let fresh = owned.is_none();
            if fresh {
                owned = crate::s2lp_bench::radio_up();
            }
            if let Some(mut r) = owned {
                analyze_into(&mut r, BANDS[band].0, chnum as u8, &mut dump_text, &mut dump_lines);
                r.shutdown();
            }
            step = 0;
            radio = None;
            running = false;
        }

        // Acting on the buttons after the frame, so one pass draws
        // one consistent picture and the radio work lands next.
        if want_band != band {
            band = want_band;
            ch = 0;
            live = [FLOOR; N];
            hold = [FLOOR; N];
            step = 0;
            if let Some(r) = radio.as_mut() {
                step = thyra_homelink::scan_setup(r, BANDS[band].0).unwrap_or(0);
            }
        }
        match (running, radio.is_some()) {
            (true, false) => match crate::s2lp_bench::radio_up() {
                Some(mut r) => {
                    step = thyra_homelink::scan_setup(&mut r, BANDS[band].0).unwrap_or(0);
                    radio = Some(r);
                    kprintln!("hunt: sweeping the {} band", BANDS[band].1);
                }
                None => running = false,
            },
            (false, true) => {
                if let Some(mut r) = radio.take() {
                    r.shutdown();
                }
                step = 0;
                kprintln!("hunt: stopped, radio released");
            }
            _ => {}
        }
    }
}
