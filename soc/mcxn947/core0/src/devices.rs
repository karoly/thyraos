//! What the chip puts in `/dev` on any board that carries it.
//!
//! Every driver the chip grows registers here so `ls /dev` has one
//! source and `cat /dev/<name>` reads it (ADR 0003). What a board adds
//! on top (the parts it soldered on) is the board's own `devices.rs`,
//! reached as `board::devices`.

use board_current as board;
use thyra_drivers::mcxn::{adc, crc, ctimer, dma, freqme, rtc, syscon, wwdt};
use thyra_drivers::powerquad::{self, PowerQuad};
use thyra_kernel::dev;
use thyra_kernel::kprintln;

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

static mut DMA_DST: [u32; 1024] = [0; 1024];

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
    let dst = unsafe { &mut *core::ptr::addr_of_mut!(DMA_DST) };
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

/// `cat /sys/npu`: the block as the two registers that reach it say,
/// which is everything public knowledge allows. `npu on` and `npu off`
/// gate and reset it, so the pair can be seen to move.
fn npu_status() {
    let (clocked, in_reset) = syscon::state(syscon::NEUTRON);
    kprintln!(
        "  {}, {}",
        if clocked { "clocked" } else { "clock gated" },
        if in_reset { "held in reset" } else { "out of reset" }
    );
    kprintln!("  no register map is published for this block; `npu on` gates and releases it");
}

static NPU_DEVICE: dev::Device = dev::Device {
    name: "npu0",
    class: dev::Class::Other("npu"),
    info: "16 INT8 MACs, 4.8 GOPS at 150 MHz; no public register map, so nothing runs on it yet",
    node: Some(board::NPU_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(npu_status),
};

thyra_cmd::command!("npu", "npu [on|off]: gate and release the neural accelerator", |args| {
    match args.trim() {
        "on" => syscon::enable(syscon::NEUTRON),
        "off" => syscon::hold_in_reset(syscon::NEUTRON),
        "" => {}
        _ => return kprintln!("usage: npu [on|off]   (state: cat /dev/npu0)"),
    }
    npu_status();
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
