//! What the chip puts in `/dev` on any board that carries it.
//!
//! Every driver the chip grows registers here so `ls /dev` has one
//! source and `cat /dev/<name>` reads it (ADR 0003). What a board adds
//! on top (the parts it soldered on) is the board's own `devices.rs`,
//! reached as `board::devices`.

use board_current as board;
use thyra_drivers::mcxn::{adc, crc, ctimer, dma, freqme, rtc, syscon, wwdt};
#[cfg(feature = "npu-nxp")]
use thyra_drivers::mcxn::npu;
use thyra_arch_armv7em::{probe_read32, probe_write32, ProbeFault};
use thyra_drivers::powerquad::{self, PowerQuad};
use thyra_kernel::dev;
use thyra_kernel::kprintln;
use thyra_nn::{Conv2d, Shape};

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "LPUART, 115200 8N1",
    node: Some(board::CONSOLE_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

/// `cat /dev/clk`: the tree as the selectors say it, the regulators,
/// and the clocks as the frequency meter measures them against the
/// crystal.
fn clk_status() {
    let t = syscon::ClockTree::read();
    kprintln!(
        "  main: SCG SCS {} AHBCLKDIV {} -> {} MHz decoded, RWSC {}",
        t.scs,
        t.ahb_div,
        t.cpu_hz().unwrap_or(0) / 1_000_000,
        t.rwsc
    );
    kprintln!(
        "  pll0: {}{}, {} MHz from its dividers; fro_hf {} MHz by its range bit",
        if t.pll0_powered { "powered" } else { "off" },
        if t.pll0_locked { ", locked" } else { "" },
        t.pll0_hz.unwrap_or(0) / 1_000_000,
        t.fro_hf_hz / 1_000_000
    );
    kprintln!(
        "  spc: core LDO level {}, DC-DC level {}, SRAM VSM {} (1 mid drive 1.0 V, 2 over drive 1.2 V)",
        t.coreldo_lvl,
        t.dcdc_lvl,
        t.sram_vsm
    );
    if !t.crystal_ready {
        return kprintln!("  crystal: not ready, nothing to measure against");
    }
    for (name, src) in [
        ("cpu", freqme::Source::CpuAhb),
        ("fro_hf", freqme::Source::FroHf),
        ("fro_12m", freqme::Source::Fro12M),
        ("osc_32k", freqme::Source::Osc32K),
    ] {
        match freqme::measure(src, freqme::Source::Crystal, board::XTAL_HZ, 16) {
            Some(hz) => kprintln!(
                "  {name}: {}.{:03} MHz against the {} MHz crystal",
                hz / 1_000_000,
                (hz % 1_000_000) / 1_000,
                board::XTAL_HZ / 1_000_000
            ),
            None => kprintln!("  {name}: no count (not running?)"),
        }
    }
}

static CLK_DEVICE: dev::Device = dev::Device {
    name: "clk",
    class: dev::Class::Other("clock"),
    info: "SCG, PLL0, SPC levels, meter",
    node: Some(board::CLK_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(clk_status),
};

// ---- the microsecond timebase ---------------------------------------------

/// `cat /dev/timer0`: the count, and the count checked against the
/// kernel's tick, since every measurement on this board is quoted in
/// these microseconds.
fn timer_status() {
    if !ctimer::running() {
        return kprintln!("  CTIMER1 is not running");
    }
    kprintln!("  {} us since boot", ctimer::micros());
    // From a tick edge, or the first tick is anywhere in its period
    // and the figure below carries up to 5 % of noise.
    let edge = thyra_kernel::timer::ticks();
    while thyra_kernel::timer::ticks() == edge {}
    let t0 = ctimer::micros();
    let start = thyra_kernel::timer::ticks();
    while thyra_kernel::timer::ticks().wrapping_sub(start) < 20 {}
    let elapsed = ctimer::micros().wrapping_sub(t0);
    let err = (elapsed as i64 - 200_000) * 1000 / 200_000;
    kprintln!(
        "  {elapsed} us across 200 ms of kernel ticks ({}{} permille)",
        if err > 0 { "+" } else { "" },
        err
    );
}

static TIMER_DEVICE: dev::Device = dev::Device {
    name: "timer0",
    class: dev::Class::Other("timer"),
    info: "us timebase on CTIMER1",
    node: Some(board::TIMER0_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(timer_status),
};

// ---- the watchdog --------------------------------------------------------------

fn wdt_status() {
    let (raw, why) = wwdt::last_reset();
    kprintln!("  last reset: {why} (CMC SSRS {raw:#x})");
    if wwdt::timed_out() {
        kprintln!("  the block remembers timing out (MOD.WDTOF)");
    }
    if wwdt::armed() {
        let (tv, tc) = wwdt::count();
        kprintln!(
            "  armed: {} of {} ms left, nobody feeding it",
            tv as u64 * 1000 / wwdt::count_hz() as u64,
            tc as u64 * 1000 / wwdt::count_hz() as u64
        );
    } else {
        kprintln!("  not armed (`wdg bite [ms]` arms it and lets it expire)");
    }
}

static WDT_DEVICE: dev::Device = dev::Device {
    name: "wdt0",
    class: dev::Class::Other("watchdog"),
    info: "windowed watchdog, 1 MHz / 4",
    node: Some(board::WDT0_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(wdt_status),
};

thyra_cmd::command!("wdg", "wdg bite [ms]: arm the watchdog and let it reset the board", |args| {
    let mut it = args.split_whitespace();
    if it.next() != Some("bite") {
        return kprintln!("usage: wdg bite [ms]   (state: cat /dev/wdt0)");
    }
    let ms: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(2000);
    if !wwdt::arm(ms) {
        return kprintln!("wdg: {ms} ms does not fit the counter (1 to 67108 ms)");
    }
    kprintln!("wdg: armed for {ms} ms and servicing nobody; the board resets shortly.");
    kprintln!("wdg: `cat /dev/wdt0` after it comes back should say the watchdog did it.");
});

// ---- the calendar ---------------------------------------------------------------

fn rtc_status() {
    let source = match rtc::source() {
        rtc::Source::Fro16K => "on the 16 kHz FRO (some percent off; no crystal ready)",
        rtc::Source::Xtal32K => "on the 32.768 kHz crystal",
    };
    let (invalid, locked) = rtc::flags();
    match rtc::now() {
        None => kprintln!("  not set since power-on ({source}); `date YYYY-MM-DD HH:MM:SS`"),
        Some(t) => {
            let (y, mo, d, h, mi, s) = rtc::civil(t);
            kprintln!("  {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC (unix {t}), {source}");
        }
    }
    let (ym, days, hm, sec, alm) = rtc::raw();
    kprintln!("  raw: YEARMON {ym:#06x} DAYS {days:#06x} HOURMIN {hm:#06x} SECONDS {sec:#06x} ALM_YEARMON {alm:#06x}");
    kprintln!(
        "  block: time {}, registers {}",
        if invalid { "invalid (power was lost)" } else { "valid" },
        if locked { "write-protected" } else { "unlocked" }
    );
    match freqme::measure(freqme::Source::Osc32K, freqme::Source::Crystal, board::XTAL_HZ, 20) {
        Some(hz) if hz > 0 => kprintln!("  32k_clk measured {hz} Hz against the 24 MHz crystal"),
        _ => kprintln!("  32k_clk not running"),
    }
}

static RTC_DEVICE: dev::Device = dev::Device {
    name: "rtc0",
    class: dev::Class::Other("rtc"),
    info: "calendar in VBAT; `date` sets it",
    node: Some(board::RTC0_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(rtc_status),
};

thyra_cmd::command!(
    "date",
    "date [YYYY-MM-DD] [HH:MM:SS]: set the calendar (read it with cat /dev/rtc0)",
    |args| {
        let now = rtc::now().unwrap_or(0);
        let (mut y, mut mo, mut d, mut h, mut mi, mut s) = rtc::civil(now);
        let mut set_any = false;
        for field in args.split_whitespace() {
            if let Some((ys, rest)) = field.split_once('-') {
                let Some((ms, ds)) = rest.split_once('-') else {
                    return kprintln!("date: want YYYY-MM-DD");
                };
                match (ys.parse(), ms.parse(), ds.parse()) {
                    (Ok(yy @ 1970..=2105), Ok(mm @ 1..=12), Ok(dd @ 1..=31)) => {
                        (y, mo, d) = (yy, mm, dd);
                        set_any = true;
                    }
                    _ => return kprintln!("date: {field} is not a date in range"),
                }
            } else if let Some((hs, rest)) = field.split_once(':') {
                let Some((mis, ss)) = rest.split_once(':') else {
                    return kprintln!("date: want HH:MM:SS");
                };
                match (hs.parse(), mis.parse(), ss.parse()) {
                    (Ok(hh @ 0..24), Ok(mm @ 0..60), Ok(sec @ 0..60)) => {
                        (h, mi, s) = (hh, mm, sec);
                        set_any = true;
                    }
                    _ => return kprintln!("date: {field} is not a time in range"),
                }
            } else {
                return kprintln!("usage: date [YYYY-MM-DD] [HH:MM:SS]");
            }
        }
        if !set_any {
            return kprintln!("usage: date [YYYY-MM-DD] [HH:MM:SS]   (read: cat /dev/rtc0)");
        }
        if !rtc::set_now(rtc::unix(y, mo, d, h, mi, s)) {
            return kprintln!("date: the calendar stayed write-protected");
        }
        rtc_status();
    }
);

// ---- the small blocks: CRC and the ADC -------------------------------------------

/// `cat /dev/crc`: the engine against the cross-board vector and a
/// software CRC-32 of a known string.
fn crc_status() {
    let hw = crc::Crc::new().crc32_mpeg2(&[0x1234_5678u32, 0x9ABC_DEF0, 0xDEAD_BEEF, 0xC0FF_EE00]);
    kprintln!(
        "  CRC-32/MPEG-2 of the four-word vector: {hw:#010x}, {}",
        if hw == 0x2496_4540 { "as expected" } else { "NOT the expected 0x24964540" }
    );
    let text = b"123456789";
    let hw = crc::Crc::new().crc32_bytes(text);
    kprintln!(
        "  CRC-32 of \"123456789\": {hw:#010x}, {}",
        if hw == 0xCBF4_3926 { "the textbook 0xcbf43926" } else { "NOT the textbook 0xcbf43926" }
    );
}

static CRC_DEVICE: dev::Device = dev::Device {
    name: "crc",
    class: dev::Class::Other("crc"),
    info: "CRC engine",
    node: Some(board::CRC0_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(crc_status),
};

fn adc_status() {
    if !adc::init(2) {
        return kprintln!("  the reference or the calibration never reported ready");
    }
    let (a, b) = adc::offset_trim();
    kprintln!("  calibrated (offset trims {a} and {b}), FRO_HF / 2 = 24 MHz, reference VREFH (3.3 V)");
    match adc::temperature_milli_c() {
        Some(t) => kprintln!("  die temperature {}.{:03} C (channel 26, NXP's constants for this part)", t / 1000, (t % 1000).unsigned_abs()),
        None => kprintln!("  the temperature conversions never landed"),
    }
}

static ADC_DEVICE: dev::Device = dev::Device {
    name: "adc0",
    class: dev::Class::Other("adc"),
    info: "16-bit ADC; `adc <channel>`",
    node: Some(board::ADC0_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(adc_status),
};

thyra_cmd::command!("adc", "adc <channel>: one averaged 16-bit reading of an ADC0 channel", |args| {
    let Ok(ch) = args.trim().parse::<u32>() else {
        return kprintln!("usage: adc <channel>   (state: cat /dev/adc0)");
    };
    if !adc::init(2) {
        return kprintln!("adc: the reference or the calibration never reported ready");
    }
    match adc::read(ch) {
        Some(v) => kprintln!("adc: channel {ch} = {} mV (raw {v} of 65535 against VREFH 3.3 V)", v * 3300 / 65535),
        None => kprintln!("adc: channel {ch}: no conversion landed"),
    }
});

// ---- DMA -------------------------------------------------------------------

/// 4 KiB of scratch the shell's commands share, one at a time: the DMA
/// test's destination and the convolution bench's output. Shared
/// because the debug suite image has about a kilobyte of RAM to spare.
static mut SCRATCH_4K: [u32; 1024] = [0; 1024];

fn dma_status() {
    dma::init();
    kprintln!(
        "  DMA0, {} channels, {} (`dmatest` copies 4 KiB of flash into RAM through channel 0)",
        dma::CHANNELS,
        if dma::enabled() { "running" } else { "HALTED (clock or reset?)" }
    );
}

static DMA_DEVICE: dev::Device = dev::Device {
    name: "dma0",
    class: dev::Class::Other("dma"),
    info: "eDMA, 16 channels; `dmatest`",
    node: Some(board::DMA0_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(dma_status),
};

thyra_cmd::command!("dmatest", "dmatest: copy 4 KiB of flash into RAM through DMA0 and compare", |_| {
    dma::init();
    // SAFETY: the one caller of this buffer, the shell thread.
    let dst = unsafe { &mut *core::ptr::addr_of_mut!(SCRATCH_4K) };
    dst.fill(0);
    // The image's own text at 4 KiB, which is neither the vector table
    // nor anything that changes.
    let src = unsafe { core::slice::from_raw_parts(0x0000_1000 as *const u32, dst.len()) };
    let t0 = ctimer::micros();
    let ok = dma::copy32(0, dst, src);
    let us = ctimer::micros().wrapping_sub(t0);
    if !ok {
        return kprintln!("dmatest: the transfer did not complete (CH_ES {:#010x})", dma::error_status(0));
    }
    match dst.iter().zip(src.iter()).position(|(a, b)| a != b) {
        None => kprintln!("dmatest: {} bytes flash -> RAM in {us} us, every word matches: PASS", dst.len() * 4),
        Some(i) => kprintln!("dmatest: word {i} is {:#010x}, expected {:#010x}: FAIL", dst[i], src[i]),
    }
});

// ---- the wired link -------------------------------------------------------
// The controller and its pads are the chip's; what the link is
// currently doing is the platform's, which owns the IP stack and is
// what `net` runs on. So the entry is here and the hook points there.

static ETH_DEVICE: dev::Device = dev::Device {
    name: "eth0",
    class: dev::Class::Other("net"),
    info: "EQOS MAC over RMII; `net` brings IP up, `ntp` and `http` use it",
    node: Some(board::ETH_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(thyra_platform::eth_status),
};

// ---- the DSP accelerator ---------------------------------------------------

/// SAFETY: the address is the board tree's.
static PQ: PowerQuad = unsafe { PowerQuad::new(board::POWERQUAD.base) };

/// Brought up once: the clock, the reset and CP0's access bits.
fn pq_up() {
    static UP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    if !UP.swap(true, core::sync::atomic::Ordering::AcqRel) {
        syscon::enable(syscon::POWERQUAD);
        PQ.init();
    }
}

/// The absolute difference of two floats, without a float library:
/// clearing the sign bit of the difference is the whole of `abs` in
/// binary32.
fn adiff(a: f32, b: f32) -> f32 {
    f32::from_bits((a - b).to_bits() & 0x7FFF_FFFF)
}

/// Millionths, for printing a float without a formatter for one. In
/// `i64`, because a thousand square roots summed overflows the smaller
/// one and prints a saturated number that looks like a result.
fn micros_of(x: f32) -> i64 {
    (x * 1_000_000.0) as i64
}

/// A float as the pieces of a fixed-point print: sign, whole part,
/// millionths. The sign is separate so a value between minus one and
/// zero does not lose it to the whole part's rounding.
fn fixed(x: f32) -> (&'static str, i64, u32) {
    let m = micros_of(x);
    (if m < 0 { "-" } else { "" }, (m / 1_000_000).abs(), (m % 1_000_000).unsigned_abs() as u32)
}

fn pq_status() {
    pq_up();
    let e = PQ.errors();
    kprintln!(
        "  CPACR {:#010x}: CP0 {}, CONTROL {:#010x}, {}",
        powerquad::cpacr(),
        if powerquad::coprocessor_enabled() { "open" } else { "CLOSED (every operation would fault)" },
        PQ.control(),
        if PQ.busy() { "an engine is running" } else { "idle" }
    );
    if e.any() {
        kprintln!(
            "  errors latched:{}{}{}{}",
            if e.overflow { " overflow" } else { "" },
            if e.nan { " nan" } else { "" },
            if e.fixed_overflow { " fixed-overflow" } else { "" },
            if e.underflow { " underflow" } else { "" }
        );
    }
    let (s, w, f) = fixed(powerquad::sqrt(2.0));
    kprintln!("  sqrt(2) = {s}{w}.{f:06} (`pq` checks the scalar engine against known values)");
}

static PQ_DEVICE: dev::Device = dev::Device {
    name: "pq0",
    class: dev::Class::Other("dsp"),
    info: "scalar engine over CP0: sqrt, 1/x, ln, e^x, sin, cos, divide; `pq` checks it",
    node: Some(board::POWERQUAD_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(pq_status),
};

// Every scalar operation against a value that is exact in binary32,
// so a wrong answer is wrong by more than rounding. The tolerance is
// generous on purpose: NXP documents these as accelerated
// approximations, and what this proves is that the right engine ran
// and the right result register was read, not that it is correctly
// rounded. The printed error is the interesting number.
thyra_cmd::command!("pq", "pq: run the PowerQUAD's scalar engine against known values", |_| {
    pq_up();
    PQ.clear_errors();
    let cases: [(&str, f32, f32); 8] = [
        ("sqrt(16)", powerquad::sqrt(16.0), 4.0),
        ("1/(4)", powerquad::inv(4.0), 0.25),
        ("1/sqrt(16)", powerquad::invsqrt(16.0), 0.25),
        ("ln(1)", powerquad::ln(1.0), 0.0),
        ("e^0", powerquad::etox(0.0), 1.0),
        ("e^-0", powerquad::etonx(0.0), 1.0),
        ("sin(0)", powerquad::sin(0.0), 0.0),
        ("cos(0)", powerquad::cos(0.0), 1.0),
    ];
    let tol = 0.001;
    let mut bad = 0;
    for (name, got, want) in cases {
        let off = adiff(got, want);
        if off > tol {
            bad += 1;
        }
        let (s, w, f) = fixed(got);
        kprintln!("  {name:<12} = {s}{w}.{f:06} (off by {} millionths)", micros_of(off));
    }
    let d = powerquad::div(1.0, 4.0);
    let off = adiff(d, 0.25);
    if off > tol {
        bad += 1;
    }
    let (s, w, f) = fixed(d);
    kprintln!("  {:<12} = {s}{w}.{f:06} (off by {} millionths)", "1/4 divide", micros_of(off));

    // What one operation costs, which is the reason the block exists.
    // Each root feeds the next, so the chain cannot be reordered, and
    // the bits are folded in with an exclusive or rather than a sum:
    // this image is soft-float, and a floating-point add in the loop
    // would be the measurement instead of the block.
    const ROOTS: u32 = 10_000;
    let mut x = 1.0e30f32;
    let mut fold = 0u32;
    let t0 = ctimer::micros();
    for _ in 0..ROOTS {
        x = powerquad::sqrt(x);
        fold ^= x.to_bits();
    }
    let us = ctimer::micros().wrapping_sub(t0);
    let ns = us as u64 * 1000 / ROOTS as u64;
    let hz = thyra_kernel::measure_cpu_hz().max(1) as u64;
    kprintln!(
        "  {ROOTS} chained square roots in {us} us: {ns} ns each, {} cycles{} (fold {fold:#010x})",
        ns * hz / 1_000_000_000,
        if cfg!(debug_assertions) {
            ", an unoptimised build, so that is the call and not the block"
        } else {
            ""
        }
    );
    let e = PQ.errors();
    kprintln!(
        "  {} of 9 within {} millionths{}: {}",
        9 - bad,
        micros_of(tol),
        if e.any() { ", errors latched" } else { "" },
        if bad == 0 && !e.any() { "PASS" } else { "FAIL" }
    );
});

/// The vector engines' workspace, and the buffers `pqmat` runs on. A
/// static, so the span the block writes has an address that outlives
/// the command and can be claimed on its behalf.
static mut PQ_TMP: [u32; 64] = [0; 64];

// The matrix engine, proved the way the CRC engine was: a product two
// people can check by hand. Also the proof of the region table, since
// the engines cannot be enabled until their workspace is claimed and
// the claim shows up in `lsmem`.
thyra_cmd::command!("pqmat", "pqmat: multiply two matrices on the PowerQUAD's matrix engine", |_| {
    pq_up();
    // SAFETY: the one user of this buffer, the shell thread, and the
    // claim below is what keeps anything else out of it.
    let tmp = unsafe { &mut *core::ptr::addr_of_mut!(PQ_TMP) };
    // This part's PowerQUAD takes over no memory of its own: the
    // workspace is lent, not claimed. A part that aliases a bank into
    // the block (the LPC55S69's SRAM4) passes that span here instead
    // of the empty list, and the call is refused if anything already
    // operates in it.
    let engines = match PQ.engines(tmp, &[], "pq0") {
        Ok(e) => e,
        Err(c) => {
            return kprintln!(
                "pqmat: refused, {} holds {:#010x} for {} bytes",
                c.held.owner,
                c.held.base,
                c.held.len
            );
        }
    };
    let (base, len) = engines.workspace();
    kprintln!("  workspace lent at {base:#010x}, {len} bytes (this part's block takes over nothing)");

    // [1 2; 3 4] times [5 6; 7 8] is [19 22; 43 50], by hand.
    let a = [1.0f32, 2.0, 3.0, 4.0];
    let b = [5.0f32, 6.0, 7.0, 8.0];
    let want = [19.0f32, 22.0, 43.0, 50.0];
    let mut out = [0.0f32; 4];
    match engines.matrix_mult(&a, &b, &mut out, 2, 2, 2) {
        Err(e) => return kprintln!("pqmat: the engine refused ({e:?})"),
        Ok(()) => {}
    }
    let mut bad = 0;
    for (got, want) in out.iter().zip(want.iter()) {
        if adiff(*got, *want) > 0.001 {
            bad += 1;
        }
    }
    let f = |i: usize| {
        let (s, w, fr) = fixed(out[i]);
        (s, w, fr)
    };
    let (s0, w0, f0) = f(0);
    let (s1, w1, f1) = f(1);
    let (s2, w2, f2) = f(2);
    let (s3, w3, f3) = f(3);
    kprintln!("  [1 2; 3 4] x [5 6; 7 8] = [{s0}{w0}.{f0:06} {s1}{w1}.{f1:06}; {s2}{w2}.{f2:06} {s3}{w3}.{f3:06}]");
    kprintln!("  wanted                    [19 22; 43 50]: {}", if bad == 0 { "PASS" } else { "FAIL" });

    // And the check the region table exists for, on the span this
    // board really does have spoken for: pretend the block aliased the
    // cross-core shared area into itself, as the LPC's does with a
    // bank, and watch the call refuse rather than take the peer core's
    // ring out from under it.
    let second = unsafe { &mut *core::ptr::addr_of_mut!(PQ_TMP) };
    let ring = (board::SHARED_SRAM.base, board::SHARED_SRAM.len);
    match PQ.engines(second, &[ring], "pq0 (pretending to alias)") {
        Ok(_) => kprintln!("  taking over {:#010x} SUCCEEDED, which it must not: FAIL", ring.0),
        Err(c) => kprintln!(
            "  taking over {:#010x} is refused, {} holds it: PASS",
            ring.0,
            c.held.owner
        ),
    }
    drop(engines);
});

// ---- the neural accelerator -------------------------------------------------

/// `cat /dev/npu0`: the gate and reset as SYSCON says them, and where
/// the block sits, which the reference manual says and NXP's header
/// does not.
fn npu_status() {
    let (clocked, in_reset) = syscon::state(syscon::NEUTRON);
    kprintln!(
        "  {}, {}",
        if clocked { "clocked" } else { "clock gated" },
        if in_reset { "held in reset" } else { "out of reset" }
    );
    kprintln!(
        "  registers at {:#010x}, 4 KiB, layout unpublished: `npu scan` maps what answers",
        board::NPU.base
    );
}

static NPU_DEVICE: dev::Device = dev::Device {
    name: "npu0",
    class: dev::Class::Other("npu"),
    info: "16 INT8 MACs, 4.8 GOPS at 150 MHz; register layout unpublished, being mapped",
    node: Some(board::NPU_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(npu_status),
};

/// A number as the shell types it: hex with or without `0x`.
fn parse_hex(s: &str) -> Option<u32> {
    let s = s.trim();
    let digits = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    u32::from_str_radix(digits, 16).ok()
}

/// One 16-word line of the scan, as the bus answered it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
    /// Every word faulted.
    Faulted,
    /// Every word answered zero.
    Zeros,
    /// Something to look at: a value, or a mix of answers and faults.
    Data,
}

/// `npu scan`: read all 1024 words of the block's window through the
/// arch's fault-tolerant probe and print what answers. Lines that are
/// all faults or all zeros are folded into ranges so the map fits on a
/// screen; a line with a value or a mixed answer is printed in full,
/// faulted words as dots.
fn npu_scan() {
    let base = board::NPU.base;
    let (clocked, in_reset) = syscon::state(syscon::NEUTRON);
    kprintln!(
        "  {:#010x} to {:#010x}, block {}, {}",
        base,
        base + 0xfff,
        if clocked { "clocked" } else { "clock gated" },
        if in_reset { "in reset" } else { "out of reset" }
    );
    let mut answered = 0u32;
    let mut faulted = 0u32;
    let mut nonzero = 0u32;
    let mut first_fault: Option<ProbeFault> = None;
    let mut run_kind: Option<Line> = None;
    let mut run_start = 0usize;
    let flush = |kind: Option<Line>, from: usize, to: usize| {
        if let Some(k) = kind {
            let what = match k {
                Line::Faulted => "bus fault",
                Line::Zeros => "zeros",
                Line::Data => return,
            };
            if to - from > 1 {
                kprintln!("  +{:03x} to +{:03x}: {what}", from * 64, to * 64 - 1);
            } else {
                kprintln!("  +{:03x} to +{:03x}: {what}", from * 64, from * 64 + 63);
            }
        }
    };
    for line in 0..64 {
        let mut vals: [Option<u32>; 16] = [None; 16];
        for (i, v) in vals.iter_mut().enumerate() {
            let off = line * 64 + i * 4;
            match probe_read32(base + off) {
                Ok(x) => {
                    *v = Some(x);
                    answered += 1;
                    if x != 0 {
                        nonzero += 1;
                    }
                }
                Err(f) => {
                    faulted += 1;
                    if first_fault.is_none() {
                        first_fault = Some(f);
                    }
                }
            }
        }
        let kind = if vals.iter().all(|v| v.is_none()) {
            Line::Faulted
        } else if vals.iter().all(|v| *v == Some(0)) {
            Line::Zeros
        } else {
            Line::Data
        };
        if run_kind != Some(kind) {
            flush(run_kind, run_start, line);
            run_kind = Some(kind);
            run_start = line;
        }
        if kind == Line::Data {
            let mut text = heapless_line(line * 64, &vals);
            kprintln!("{}", text.as_str());
            text.clear();
        }
    }
    flush(run_kind, run_start, 64);
    kprintln!(
        "  {answered} words answered ({nonzero} not zero), {faulted} faulted{}",
        match first_fault {
            Some(f) => {
                kprintln!("  first fault: {} (cfsr {:#010x})", f.describe(), f.cfsr);
                ""
            }
            None => "",
        }
    );
}

/// Format one scan line without allocating: `+off: v v v ...`, a
/// faulted word as eight dots.
fn heapless_line(off: usize, vals: &[Option<u32>; 16]) -> LineBuf {
    let mut b = LineBuf::new();
    b.push_str("  +");
    b.push_hex(off as u32, 3);
    b.push_str(":");
    for v in vals {
        b.push_str(" ");
        match v {
            Some(x) => b.push_hex(*x, 8),
            None => b.push_str("........"),
        }
    }
    b
}

/// A fixed line buffer for the scan's output.
struct LineBuf {
    bytes: [u8; 160],
    len: usize,
}

impl LineBuf {
    const fn new() -> Self {
        LineBuf { bytes: [0; 160], len: 0 }
    }
    fn push_str(&mut self, s: &str) {
        for &c in s.as_bytes() {
            if self.len < self.bytes.len() {
                self.bytes[self.len] = c;
                self.len += 1;
            }
        }
    }
    fn push_hex(&mut self, v: u32, digits: usize) {
        for i in (0..digits).rev() {
            let nibble = ((v >> (i * 4)) & 0xf) as u8;
            let c = if nibble < 10 { b'0' + nibble } else { b'a' + nibble - 10 };
            if self.len < self.bytes.len() {
                self.bytes[self.len] = c;
                self.len += 1;
            }
        }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
    fn clear(&mut self) {
        self.len = 0;
    }
}

/// `npu mask`: for each word of the 1 KiB register file, write all
/// ones and read back (the bits that can be set), write zeros and read
/// back (the bits that cannot be cleared), then restore what was there.
/// Only words with a writable or a stuck bit are printed. Offset 0 is
/// taken last: if anything in the file starts the block, it is the
/// likeliest, and by then the rest of the map is already on the screen.
fn npu_mask() {
    let base = board::NPU.base;
    let (clocked, in_reset) = syscon::state(syscon::NEUTRON);
    if !clocked || in_reset {
        return kprintln!("  the block is {}: `npu on` first", if in_reset { "in reset" } else { "clock gated" });
    }
    kprintln!("  offset   reads      settable   stuck-at-1");
    let mut registers = 0;
    for i in (1..256).chain(core::iter::once(0)) {
        let addr = base + i * 4;
        let (Ok(orig), Ok(())) = (probe_read32(addr), probe_write32(addr, 0xffff_ffff)) else {
            kprintln!("  +{:03x}: fault", i * 4);
            continue;
        };
        let ones = probe_read32(addr).unwrap_or(0);
        let _ = probe_write32(addr, 0);
        let zeros = probe_read32(addr).unwrap_or(0);
        let _ = probe_write32(addr, orig);
        if ones != 0 || zeros != 0 || orig != 0 {
            registers += 1;
            kprintln!("  +{:03x}    {orig:08x}   {ones:08x}   {zeros:08x}", i * 4);
        }
    }
    kprintln!("  {registers} words hold something; +020 now reads {:#010x}", probe_read32(base + 0x20).unwrap_or(0));
}

/// `npu trigger`: which register, written on its own, makes the block
/// do something? Write all ones to each word in turn, read the two
/// words that moved during `npu mask` (+000 and +0d4), write the word
/// back to zero, and report every write after which either is not
/// zero; reset the block after such a write so the next word starts
/// clean. The identity word and +000 itself are skipped.
fn npu_trigger() {
    let base = board::NPU.base;
    let (clocked, in_reset) = syscon::state(syscon::NEUTRON);
    if !clocked || in_reset {
        return kprintln!("  the block is {}: `npu on` first", if in_reset { "in reset" } else { "clock gated" });
    }
    let status = || (probe_read32(base).unwrap_or(0), probe_read32(base + 0xd4).unwrap_or(0));
    let mut hits = 0;
    for i in 1..255 {
        let addr = base + i * 4;
        if probe_write32(addr, 0xffff_ffff).is_err() {
            continue;
        }
        let (a, b) = status();
        let _ = probe_write32(addr, 0);
        let (c, d) = status();
        if a != 0 || b != 0 || c != 0 || d != 0 {
            hits += 1;
            kprintln!(
                "  +{:03x} <- ffffffff: +000 {a:#010x}, +0d4 {b:#010x}; after writing it back to 0: +000 {c:#010x}, +0d4 {d:#010x}",
                i * 4
            );
            syscon::hold_in_reset(syscon::NEUTRON);
            syscon::enable(syscon::NEUTRON);
        }
    }
    let (a, b) = status();
    kprintln!("  {hits} writes moved the block; it now reads +000 {a:#010x}, +0d4 {b:#010x}");
}

thyra_cmd::command!(
    "npu",
    "npu [on|off|scan|mask|trigger|rd <off>|wr <off> <val>]: gate, map and poke the neural accelerator",
    |args| {
        let mut words = args.split_whitespace();
        match words.next().unwrap_or("") {
            "on" => syscon::enable(syscon::NEUTRON),
            "off" => syscon::hold_in_reset(syscon::NEUTRON),
            "scan" => return npu_scan(),
            "mask" => return npu_mask(),
            "trigger" => return npu_trigger(),
            "rd" => {
                let Some(off) = words.next().and_then(parse_hex).filter(|o| *o < 0x1000) else {
                    return kprintln!("usage: npu rd <offset below 0x1000, hex>");
                };
                return match probe_read32(board::NPU.base + off as usize) {
                    Ok(v) => kprintln!("  +{off:03x} = {v:#010x}"),
                    Err(f) => kprintln!("  +{off:03x}: {} (cfsr {:#010x})", f.describe(), f.cfsr),
                };
            }
            "wr" => {
                let off = words.next().and_then(parse_hex).filter(|o| *o < 0x1000);
                let val = words.next().and_then(parse_hex);
                let (Some(off), Some(val)) = (off, val) else {
                    return kprintln!("usage: npu wr <offset below 0x1000, hex> <value, hex>");
                };
                return match probe_write32(board::NPU.base + off as usize, val) {
                    Ok(()) => match probe_read32(board::NPU.base + off as usize) {
                        Ok(v) => kprintln!("  +{off:03x} <- {val:#010x}, reads back {v:#010x}"),
                        Err(f) => kprintln!("  +{off:03x} <- {val:#010x}, read back {}", f.describe()),
                    },
                    Err(f) => kprintln!("  +{off:03x} <- {val:#010x}: {} (cfsr {:#010x})", f.describe(), f.cfsr),
                };
            }
            "" => {}
            _ => return kprintln!("usage: npu [on|off|scan|mask|trigger|rd <off>|wr <off> <val>]   (state: cat /dev/npu0)"),
        }
        npu_status();
    }
);

// ---- the number the accelerator has to beat ---------------------------------

/// One convolution layer sized like the early layers of a small vision
/// model: 16 by 16 pixels of 8 channels in, 16 filters of 3 by 3,
/// stride 1, one pixel of padding. That is 294,912 multiply-accumulates,
/// which the accelerator's 16 per cycle would finish in 18,432 cycles.
const CONV_IN: Shape = Shape { h: 16, w: 16, c: 8 };
const CONV_OC: usize = 16;
const CONV_K: usize = 3;
/// The input and the weights are fixed pseudo-random patterns computed
/// at compile time, so they live in flash: every run and every
/// implementation sees the same data, the output fold is comparable
/// across them, and the debug suite image, which has about a kilobyte
/// of RAM to spare, does not pay for them. The output goes to the shared
/// scratch.
static CONV_INPUT: [i8; CONV_IN.len()] = fill(0x1234_5678);
static CONV_WEIGHTS: [i8; CONV_OC * CONV_K * CONV_K * CONV_IN.c] = fill(0x9abc_def0);
const CONV_OUT_LEN: usize = CONV_IN.h * CONV_IN.w * CONV_OC;
const _: () = assert!(CONV_OUT_LEN <= 4096, "the convolution's output must fit the shared scratch");

/// A buffer of pseudo-random bytes from a linear congruential
/// generator, evaluated by the compiler.
const fn fill<const N: usize>(mut seed: u32) -> [i8; N] {
    let mut buf = [0i8; N];
    let mut i = 0;
    while i < N {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        buf[i] = (seed >> 24) as i8;
        i += 1;
    }
    buf
}

thyra_cmd::command!("conv8", "conv8: one INT8 convolution layer on this core, timed, the accelerator's number to beat", |_| {
    // SAFETY: the shell thread is the only user of the scratch, and an
    // array of words is a valid array of bytes.
    let out = unsafe {
        core::slice::from_raw_parts_mut(core::ptr::addr_of_mut!(SCRATCH_4K) as *mut i8, CONV_OUT_LEN)
    };
    let (input, weights) = (&CONV_INPUT, &CONV_WEIGHTS);
    let bias = [0i32; CONV_OC];
    // One part in 8192: 72 products of two 8-bit values reach about
    // a million, so the outputs spread over the 8-bit range without
    // all saturating.
    let scale = [4u16; CONV_OC];
    let shift = [15u8; CONV_OC];
    let conv = Conv2d {
        input: CONV_IN,
        out_channels: CONV_OC,
        kh: CONV_K,
        kw: CONV_K,
        stride: 1,
        pad: 1,
        weights,
        bias: &bias,
        scale: &scale,
        shift: &shift,
        in_zero: -3,
        out_zero: 5,
        relu: true,
    };
    let macs = conv.macs().unwrap_or(0);
    let t0 = ctimer::micros();
    let ran = conv.run(input, out);
    let us = ctimer::micros().wrapping_sub(t0).max(1);
    if let Err(e) = ran {
        return kprintln!("conv8: the layer refused ({e:?})");
    }
    let mut fold = 0u32;
    for (i, v) in out.iter().enumerate() {
        fold = fold.rotate_left(5) ^ (*v as u8 as u32) ^ (i as u32);
    }
    let hz = thyra_kernel::measure_cpu_hz().max(1) as u64;
    let cycles = us as u64 * hz / 1_000_000;
    let npu_cycles = macs / 16;
    kprintln!(
        "  {}x{}x{} in, {} filters of {}x{}, {} MACs: {us} us, {} MACs/us, {} cycles/MAC (fold {fold:#010x})",
        CONV_IN.h,
        CONV_IN.w,
        CONV_IN.c,
        CONV_OC,
        CONV_K,
        CONV_K,
        macs,
        macs / us as u64,
        cycles / macs.max(1)
    );
    kprintln!(
        "  the accelerator's bound is 16 MACs/cycle: {npu_cycles} cycles, {} us at {} MHz{}",
        npu_cycles * 1_000_000 / hz,
        hz / 1_000_000,
        if cfg!(debug_assertions) {
            "; this is an unoptimised build, so the core's number is the build's, not the core's"
        } else {
            ""
        }
    );
});

/// The header buses: I2C on LP_FLEXCOMM 2 (P4.0 SDA, P4.1 SCL) and SPI
/// on LP_FLEXCOMM 1 (P0.24 SOUT, P0.25 SIN, P0.26 SCK), the pins the
/// SDK's examples use for the Arduino and mikroBUS headers.
const I2C_FLEXCOMM: usize = 2;
const I2C_SDA: (u8, u8, u8) = (4, 0, 2);
const I2C_SCL: (u8, u8, u8) = (4, 1, 2);
const SPI_FLEXCOMM: usize = 1;
const SPI_SOUT: (u8, u8, u8) = (0, 24, 2);
const SPI_SIN: (u8, u8, u8) = (0, 25, 2);
const SPI_SCK: (u8, u8, u8) = (0, 26, 2);

fn hex_bytes<'a>(words: impl Iterator<Item = &'a str>, out: &mut [u8]) -> usize {
    let mut n = 0;
    for w in words {
        if n == out.len() {
            break;
        }
        if let Ok(v) = u8::from_str_radix(w.trim_start_matches("0x"), 16) {
            out[n] = v;
            n += 1;
        }
    }
    n
}

thyra_cmd::command!("i2c", "i2c scan [KHZ] | rd ADDR REG [N] | wr ADDR HEX.. : LPI2C on LP_FLEXCOMM 2 (P4.0 SDA, P4.1 SCL)", |args| {
    use thyra_drivers::mcxn::lpi2c::I2c;
    use thyra_hal::{BusError, I2cBus};
    let mut w = args.split_whitespace();
    let sub = w.next().unwrap_or("");
    let khz: u32 = if sub == "scan" { w.clone().next().and_then(|s| s.parse().ok()).unwrap_or(100) } else { 100 };
    let Some(mut bus) = I2c::new(I2C_FLEXCOMM, khz * 1000, I2C_SDA, I2C_SCL) else {
        return kprintln!("  no I2C timing for {khz} kHz from 12 MHz");
    };
    match sub {
        "scan" => {
            if !bus.idle() {
                kprintln!("  the bus is not idle (a line held low? no pull-ups?), status {:#010x}", bus.status());
            }
            let mut found = 0;
            for addr in 0x08u8..0x78 {
                match bus.write(addr, &[]) {
                    Ok(()) => {
                        kprintln!("  device at {addr:#04x}");
                        found += 1;
                    }
                    Err(BusError::Nack) => {}
                    Err(e) => return kprintln!("  at {addr:#04x}: {e:?}, status {:#010x}; stopping", bus.status()),
                }
            }
            kprintln!("  {found} device(s) at {khz} kHz");
        }
        "rd" => {
            let addr = w.next().and_then(|s| u8::from_str_radix(s.trim_start_matches("0x"), 16).ok());
            let reg = w.next().and_then(|s| u8::from_str_radix(s.trim_start_matches("0x"), 16).ok());
            let n: usize = w.next().and_then(|s| s.parse().ok()).unwrap_or(1);
            let (Some(addr), Some(reg)) = (addr, reg) else { return kprintln!("  usage: i2c rd ADDR REG [N]") };
            let mut buf = [0u8; 32];
            let n = n.min(buf.len());
            match bus.write_read(addr, &[reg], &mut buf[..n]) {
                Ok(()) => {
                    let mut line = [0u8; 96];
                    let mut k = 0;
                    for b in &buf[..n] {
                        const HEX: &[u8; 16] = b"0123456789abcdef";
                        line[k] = HEX[(b >> 4) as usize];
                        line[k + 1] = HEX[(b & 15) as usize];
                        line[k + 2] = b' ';
                        k += 3;
                    }
                    kprintln!("  {addr:#04x}[{reg:#04x}]: {}", core::str::from_utf8(&line[..k]).unwrap_or(""));
                }
                Err(e) => kprintln!("  {e:?}, status {:#010x}", bus.status()),
            }
        }
        "wr" => {
            let Some(addr) = w.next().and_then(|s| u8::from_str_radix(s.trim_start_matches("0x"), 16).ok()) else { return kprintln!("  usage: i2c wr ADDR HEX..") };
            let mut data = [0u8; 32];
            let n = hex_bytes(w, &mut data);
            match bus.write(addr, &data[..n]) {
                Ok(()) => kprintln!("  {n} byte(s) acknowledged"),
                Err(e) => kprintln!("  {e:?}, status {:#010x}", bus.status()),
            }
        }
        _ => kprintln!("  usage: i2c scan [KHZ] | rd ADDR REG [N] | wr ADDR HEX.."),
    }
});

thyra_cmd::command!("spi", "spi loop [N] [KHZ] [MODE] | xfer HEX.. : LPSPI on LP_FLEXCOMM 1 (P0.24 SOUT, P0.25 SIN, P0.26 SCK); loop needs SOUT wired to SIN", |args| {
    use thyra_drivers::mcxn::lpspi::Spi;
    use thyra_hal::SpiBus;
    let mut w = args.split_whitespace();
    let sub = w.next().unwrap_or("");
    match sub {
        "loop" => {
            let n: usize = w.next().and_then(|s| s.parse().ok()).unwrap_or(256);
            let khz: u32 = w.next().and_then(|s| s.parse().ok()).unwrap_or(1000);
            let mode: u8 = w.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let Some((mut bus, actual)) = Spi::new(SPI_FLEXCOMM, mode, khz * 1000, SPI_SOUT, SPI_SIN, SPI_SCK) else {
                return kprintln!("  no SPI divider for {khz} kHz from 12 MHz");
            };
            let mut tx = [0u8; 64];
            let mut rx = [0u8; 64];
            let mut bad = 0usize;
            let mut done = 0usize;
            let mut seed = 0x2545_F491u32;
            let t0 = ctimer::micros();
            while done < n {
                let chunk = (n - done).min(tx.len());
                for b in tx[..chunk].iter_mut() {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *b = (seed >> 24) as u8;
                }
                if let Err(e) = bus.transfer(&tx[..chunk], &mut rx[..chunk]) {
                    return kprintln!("  {e:?} after {done} bytes");
                }
                bad += tx[..chunk].iter().zip(&rx[..chunk]).filter(|(a, b)| a != b).count();
                done += chunk;
            }
            let us = ctimer::micros().wrapping_sub(t0);
            kprintln!("  {n} bytes at {} kHz mode {mode}: {bad} mismatched in {us} us ({} kbit/s on the wire)", actual / 1000, if us > 0 { (n as u32 * 8 * 1000) / us } else { 0 });
            if bad == n {
                kprintln!("  every byte differs: is P0.24 wired to P0.25 (Arduino D11 to D12)?");
            }
        }
        "xfer" => {
            let Some((mut bus, _)) = Spi::new(SPI_FLEXCOMM, 0, 1_000_000, SPI_SOUT, SPI_SIN, SPI_SCK) else { return };
            let mut tx = [0u8; 32];
            let n = hex_bytes(w, &mut tx);
            let mut rx = [0u8; 32];
            match bus.transfer(&tx[..n], &mut rx[..n]) {
                Ok(()) => {
                    let mut line = [0u8; 96];
                    let mut k = 0;
                    for b in &rx[..n] {
                        const HEX: &[u8; 16] = b"0123456789abcdef";
                        line[k] = HEX[(b >> 4) as usize];
                        line[k + 1] = HEX[(b & 15) as usize];
                        line[k + 2] = b' ';
                        k += 3;
                    }
                    kprintln!("  in: {}", core::str::from_utf8(&line[..k]).unwrap_or(""));
                }
                Err(e) => kprintln!("  {e:?}"),
            }
        }
        _ => kprintln!("  usage: spi loop [N] [KHZ] [MODE] | xfer HEX.."),
    }
});

fn can_frame_line(f: &thyra_drivers::mcxn::flexcan::Frame) -> ([u8; 40], usize) {
    // "id 0x123 std len 8  00 11 22 ..." without core::fmt in the hot path.
    let mut out = [0u8; 40];
    let mut n = 0;
    for &b in &f.data[..f.len as usize] {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        out[n] = HEX[(b >> 4) as usize];
        out[n + 1] = HEX[(b & 15) as usize];
        out[n + 2] = b' ';
        n += 3;
    }
    (out, n)
}

thyra_cmd::command!("can", "can up [BITRATE] [loop] | send ID [HEX..] | recv [N] [MS] | stat | listen on|off | rd OFF: FlexCAN0 on P1.10/P1.11", |args| {
    use thyra_drivers::mcxn::flexcan;
    let mut w = args.split_whitespace();
    match w.next() {
        Some("up") => {
            let rate = w.next().and_then(|s| s.parse().ok()).unwrap_or(500_000);
            let lb = w.next() == Some("loop");
            match flexcan::up(rate, lb) {
                Ok(()) => kprintln!("  CAN0 up at {rate} bit/s{}", if lb { " (loopback)" } else { "" }),
                Err(e) => kprintln!("  can: {e}"),
            }
        }
        Some("send") => {
            let Some(id) = w.next().and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok()) else {
                return kprintln!("  usage: can send ID [HEX..]");
            };
            let mut data = [0u8; 8];
            let mut n = 0;
            for b in w.take(8) {
                if let Ok(v) = u8::from_str_radix(b, 16) {
                    data[n] = v;
                    n += 1;
                }
            }
            let f = flexcan::Frame::new(id, &data[..n]);
            kprintln!("  {}", if flexcan::send(&f, 2_000_000) { "sent" } else { "not acknowledged (no other node? bus off?)" });
        }
        Some("recv") => {
            let count: u32 = w.next().and_then(|s| s.parse().ok()).unwrap_or(1);
            let ms: u32 = w.next().and_then(|s| s.parse().ok()).unwrap_or(2000);
            for _ in 0..count {
                match flexcan::recv(ms / 10) {
                    Some(f) => {
                        let (line, n) = can_frame_line(&f);
                        kprintln!("  id {:#05x} {} len {} {}", f.id, if f.extended { "ext" } else { "std" }, f.len, core::str::from_utf8(&line[..n]).unwrap_or(""));
                    }
                    None => return kprintln!("  nothing in {ms} ms"),
                }
            }
        }
        Some("stat") => {
            let (fault, txe, rxe, tx, rx, irqs, over) = flexcan::stats();
            kprintln!("  fault state {} (0 active, 1 passive, 2 bus off), errors tx {txe} rx {rxe}; frames sent {tx}, received {rx}, interrupts {irqs}, overruns {over}", fault);
        }
        Some("listen") => flexcan::listen_only(w.next() == Some("on")),
        Some("rd") => {
            let off = w.next().and_then(|s| usize::from_str_radix(s.trim_start_matches("0x"), 16).ok()).unwrap_or(0);
            kprintln!("  +{off:#05x} = {:#010x}", flexcan::raw(off));
        }
        _ => kprintln!("  usage: can up [BITRATE] [loop] | send ID [HEX..] | recv [N] [MS] | stat | listen on|off | rd OFF"),
    }
});

#[cfg(feature = "npu-nxp")]
thyra_cmd::command!("npunxp", "npunxp [trace|native|replay|model]: run one convolution on the NPU through NXP's runtime and check it; `trace` logs every register write, `native` replays the program through our own driver", |args| {
    match args.trim() {
        "trace" => crate::neutron::run_traced(),
        "native" => crate::neutron::run_native(),
        "replay" => crate::neutron::run_replay(),
        #[cfg(feature = "board-app")]
        m if m.starts_with("model") => crate::neutron::run_model(m["model".len()..].trim()),
        _ => crate::neutron::run(),
    }
});

pub fn register() {
    // Latch why the part came up before anything else can reset it.
    let _ = wwdt::last_reset();
    if rtc::init() {
        kprintln!("rtc: calendar kept across the reset");
    }
    for d in [&CONSOLE_DEVICE, &CLK_DEVICE, &TIMER_DEVICE, &WDT_DEVICE, &RTC_DEVICE, &CRC_DEVICE, &ADC_DEVICE, &DMA_DEVICE, &ETH_DEVICE, &PQ_DEVICE, &NPU_DEVICE] {
        if !dev::register(d) {
            kprintln!("dev: no slot for {}", d.name);
        }
    }
}
