//! What the chip puts in `/dev` on any board that carries it.
//!
//! Every driver the chip grows registers here so `ls /dev` has one
//! source and `cat /dev/<name>` reads it (ADR 0003). What a board adds
//! on top (the parts it soldered on and the headers it exposes) is the
//! board's own `devices.rs`, reached as `board::devices`.

use board_current as board;
use thyra_drivers::lpc55::{adc, crc, ctimer, dma, freqme, hashcrypt, iocon, rng, rtc, syscon, wwdt};
use thyra_kernel::dev;
use thyra_kernel::kprintln;

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "Flexcomm USART on the board's console pins, 115200 8N1",
    node: Some(board::CONSOLE_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

/// `cat /dev/clk`: the tree as the selectors say it, and the main
/// clock and the FROs as the frequency meter measures them against
/// the crystal.
fn clk_status() {
    let t = syscon::ClockTree::read(board::XTAL_HZ);
    kprintln!(
        "  main: MAINCLKSELA {} MAINCLKSELB {} AHBCLKDIV {} -> {} MHz decoded, FLASHTIM {}",
        t.sel_a,
        t.sel_b,
        t.ahb_div,
        t.cpu_hz().unwrap_or(0) / 1_000_000,
        t.flashtim
    );
    kprintln!(
        "  pll0: source {} N {} M {} P {} {}{}",
        t.pll0_sel,
        t.pll0_n,
        t.pll0_m,
        t.pll0_p,
        if t.pll0_powered { "powered" } else { "off" },
        if t.pll0_locked { ", locked" } else { "" }
    );
    if !t.crystal_ready {
        return kprintln!("  crystal: not ready, nothing to measure against");
    }
    let mhz = |hz: u32| (hz / 1_000_000, (hz % 1_000_000) / 1_000);
    for (name, src) in [
        ("main", freqme::Source::Main),
        ("fro_hf", freqme::Source::Fro96M),
        ("fro_12m", freqme::Source::Fro12M),
        ("fro_1m", freqme::Source::Fro1M),
        ("osc_32k", freqme::Source::Osc32K),
    ] {
        match freqme::measure(src, freqme::Source::Crystal, board::XTAL_HZ, 16) {
            Some(hz) => {
                let (m, k) = mhz(hz);
                kprintln!("  {name}: {m}.{k:03} MHz against the {} MHz crystal", board::XTAL_HZ / 1_000_000)
            }
            None => kprintln!("  {name}: no count (not running?)"),
        }
    }
}

static CLK_DEVICE: dev::Device = dev::Device {
    name: "clk",
    class: dev::Class::Other("clock"),
    info: "clock tree: SYSCON selectors, PLL0, and the frequency meter against the board's crystal",
    node: None,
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
        return kprintln!("  CTIMER0 is not running");
    }
    kprintln!("  {} us since boot", ctimer::micros());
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
    info: "microsecond timebase on CTIMER0 from the main clock, 32-bit and wrapping",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(timer_status),
};

// ---- the watchdog --------------------------------------------------------------

fn wdt_status() {
    let (raw, why) = wwdt::last_reset();
    kprintln!("  last reset: {why} (AOREG1 causes {raw:#x})");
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
    // The 1 MHz FRO it counts is 15 % loose by the manual; the meter
    // says what it actually is, once the divider runs.
    match freqme::measure(freqme::Source::Fro1M, freqme::Source::Crystal, board::XTAL_HZ, 16) {
        Some(hz) => kprintln!("  wdt_clk measured {}.{:03} MHz against the crystal", hz / 1_000_000, (hz % 1_000_000) / 1_000),
        None => kprintln!("  wdt_clk not running (its divider is halted until the watchdog is armed)"),
    }
}

static WDT_DEVICE: dev::Device = dev::Device {
    name: "wdt0",
    class: dev::Class::Other("watchdog"),
    info: "windowed watchdog on the 1 MHz FRO / 4; cannot be disarmed once armed",
    node: None,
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
        rtc::Source::Fro32K => "on the 32 kHz FRO (some percent off; the crystal is still starting)",
        rtc::Source::Xtal32K => "on the 32.768 kHz crystal",
    };
    match rtc::now() {
        None => kprintln!("  not set since power-on ({source}); `date YYYY-MM-DD HH:MM:SS`"),
        Some(t) => {
            let (y, mo, d, h, mi, s) = rtc::civil(t);
            kprintln!("  {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC (unix {t}), {source}");
        }
    }
    match freqme::measure(freqme::Source::Osc32K, freqme::Source::Crystal, board::XTAL_HZ, 20) {
        Some(hz) => kprintln!("  32k_clk measured {hz} Hz against the 16 MHz crystal"),
        None => kprintln!("  32k_clk not running"),
    }
}

static RTC_DEVICE: dev::Device = dev::Device {
    name: "rtc0",
    class: dev::Class::Other("rtc"),
    info: "seconds counter in the always-on domain (survives reset; `date` sets it)",
    node: None,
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
        rtc::set_now(rtc::unix(y, mo, d, h, mi, s));
        rtc_status();
    }
);

// ---- the small blocks: CRC, RNG, SHA-256, ADC, temperature ------------------------

/// The CRC engine, against the vector every board's engine is checked
/// with: 0x24964540 is the CRC-32/MPEG-2 of these four words, the sum
/// the STM32 and XMC engines give.
fn crc_status() {
    let hw = crc::Crc::new().crc32_mpeg2(&[0x1234_5678u32, 0x9ABC_DEF0, 0xDEAD_BEEF, 0xC0FF_EE00]);
    kprintln!(
        "  CRC-32/MPEG-2, test vector {hw:#010x} ({})",
        if hw == 0x2496_4540 { "as expected" } else { "NOT the expected 0x24964540" }
    );
}

static CRC_DEVICE: dev::Device = dev::Device {
    name: "crc0",
    class: dev::Class::Other("crc"),
    info: "CRC engine: CCITT, CRC-16 and CRC-32 with reversal and complement options",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(crc_status),
};

thyra_cmd::command!("crc", "crc: hardware CRC-32 against a software implementation", |_| {
    let data = [0x1234_5678u32, 0x9ABC_DEF0, 0xDEAD_BEEF, 0xC0FF_EE00];
    let hw = crc::Crc::new().crc32(&data);
    // The reflected CRC-32 over the words' bytes, low byte first.
    let mut sw: u32 = 0xFFFF_FFFF;
    for &w in &data {
        for b in w.to_le_bytes() {
            sw ^= b as u32;
            for _ in 0..8 {
                sw = if sw & 1 != 0 { (sw >> 1) ^ 0xEDB8_8320 } else { sw >> 1 };
            }
        }
    }
    let sw = !sw;
    kprintln!("crc: hardware {hw:#010x}, software {sw:#010x}: {}", if hw == sw { "MATCH" } else { "MISMATCH" });
});

fn rng_status() {
    let Some(mut r) = rng::Rng::new() else {
        return kprintln!("  the online test never settled; the generator is not to be trusted");
    };
    kprintln!("  online chi-squared test settled with SHIFT4X {}", r.shift4x);
    let (_, counter, cfg, test) = rng::raw();
    kprintln!("  COUNTER_VAL {counter:#x}, COUNTER_CFG {cfg:#x}, ONLINE_TEST_VAL {test:#x}");
    let start = ctimer::micros();
    let mut words = [0u32; 4];
    for w in words.iter_mut() {
        match r.next() {
            Some(v) => *w = v,
            None => return kprintln!("  stopped refreshing"),
        }
    }
    kprintln!(
        "  {:#010x} {:#010x} {:#010x} {:#010x} ({} us for four)",
        words[0],
        words[1],
        words[2],
        words[3],
        ctimer::micros().wrapping_sub(start)
    );
    // A crude sanity: ones in 256 words, which should sit near half.
    let mut ones = 0u32;
    for _ in 0..256 {
        match r.next() {
            Some(v) => ones += v.count_ones(),
            None => return kprintln!("  stopped refreshing"),
        }
    }
    kprintln!("  {ones} of 8192 bits set across 256 words ({} %)", ones * 100 / 8192);
}

static RNG_DEVICE: dev::Device = dev::Device {
    name: "rng0",
    class: dev::Class::Rng,
    info: "true random number generator with the manual's online chi-squared test",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(rng_status),
};

fn hex<'a>(out: &'a mut [u8; 64], digest: &[u8; 32]) -> &'a str {
    const H: &[u8; 16] = b"0123456789abcdef";
    for (i, b) in digest.iter().enumerate() {
        out[2 * i] = H[(b >> 4) as usize];
        out[2 * i + 1] = H[(b & 0xf) as usize];
    }
    core::str::from_utf8(out).unwrap_or("?")
}

/// SHA-256 of "abc", the standard's own first test vector.
fn hash_status() {
    const ABC: [u8; 32] = [
        0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22, 0x23,
        0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad,
    ];
    match hashcrypt::sha256(b"abc") {
        None => kprintln!("  the engine reported an error or never finished"),
        Some(d) => {
            let mut buf = [0u8; 64];
            kprintln!("  sha256(\"abc\") = {} ({})", hex(&mut buf, &d), if d == ABC { "as expected" } else { "NOT the standard's vector" });
        }
    }
}

static HASH_DEVICE: dev::Device = dev::Device {
    name: "hash0",
    class: dev::Class::Other("hash"),
    info: "Hash-Crypt: SHA-1, SHA-256 and AES; `sha256 <text>` hashes a string",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(hash_status),
};

thyra_cmd::command!("sha256", "sha256 <text>: hash the text with the Hash-Crypt engine", |args| {
    match hashcrypt::sha256(args.as_bytes()) {
        None => kprintln!("sha256: the engine reported an error"),
        Some(d) => {
            let mut buf = [0u8; 64];
            kprintln!("{}", hex(&mut buf, &d));
        }
    }
});

/// The ADC on its internal channels: the supply and the bandgap, in
/// millivolts against a 3.3 V reference at 16 bits.
fn adc_status() {
    if !adc::init(4) {
        return kprintln!("  calibration never reported ready");
    }
    let (a, b) = adc::offset_trim();
    kprintln!("  calibrated (offset trims {a} and {b}), FRO 96 MHz / 4 = 24 MHz");
    let mv = |raw: u32| raw * 3300 / 65535;
    match (adc::read(adc::CH_VDDA), adc::read(adc::CH_BANDGAP)) {
        (Some(v), Some(bg)) => kprintln!(
            "  VDDA {} mV (raw {v}), bandgap {} mV (raw {bg}); the bandgap is 1.0 V by design",
            mv(v),
            mv(bg)
        ),
        _ => kprintln!("  a conversion never landed"),
    }
}

static ADC_DEVICE: dev::Device = dev::Device {
    name: "adc0",
    class: dev::Class::Other("adc"),
    info: "16-bit ADC; `adc <channel>` reads ADC0_n (0 is P0.23), internal 12 VDDA, 13 bandgap",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(adc_status),
};

thyra_cmd::command!("adc", "adc <channel>: one averaged reading of an ADC channel", |args| {
    let Ok(ch) = args.trim().parse::<u32>() else {
        return kprintln!("usage: adc <channel>   (0 to 15 external, 12 VDDA, 13 bandgap; state: cat /dev/adc0)");
    };
    if !adc::init(4) {
        return kprintln!("adc: calibration never reported ready");
    }
    if ch == 0 {
        // ADC0_0 is P0.23: analog needs the digital input off and the
        // analog switch closed (UM11126 15.4.2.5).
        iocon::analog(0, 23);
    }
    match adc::read(ch) {
        Some(v) => kprintln!("adc: channel {ch} = {} mV (raw {v} of 65535)", v * 3300 / 65535),
        None => kprintln!("adc: the conversion never landed"),
    }
});

fn temp_status() {
    if !adc::init(16) {
        return kprintln!("  calibration never reported ready");
    }
    match adc::temperature_milli_c() {
        Some(mc) => kprintln!("  {}.{} degC (the manual's own accuracy claim is 4 degrees)", mc / 1000, (mc % 1000).unsigned_abs() / 100),
        None => kprintln!("  the sensor's conversions never landed"),
    }
}

static TEMP_DEVICE: dev::Device = dev::Device {
    name: "temp0",
    class: dev::Class::Other("sensor"),
    info: "die temperature from the ADC's channel 26, the manual's formula for revision 1B",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(temp_status),
};

// ---- the DMA controller ----------------------------------------------------------

/// The destination for `dmatest`: a fixed address the controller can
/// reach, 4 KiB.
static mut DMA_DST: [u32; 1024] = [0; 1024];

fn dma_status() {
    dma::init();
    kprintln!(
        "  DMA0, {} channels, {}",
        dma::CHANNELS,
        if dma::enabled() { "enabled" } else { "NOT enabled (clock or reset?)" }
    );
}

static DMA_DEVICE: dev::Device = dev::Device {
    name: "dma0",
    class: dev::Class::Other("dma"),
    info: "DMA0, 23 channels with a descriptor table in RAM (`dmatest` exercises it)",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(dma_status),
};

// A transfer either moves the right bytes or it does not, so this is a
// test and keeps a verb. The source is the image's own flash, real data
// at a known address that the CPU can read back to say whether the
// controller agreed.
thyra_cmd::command!("dmatest", "dmatest: copy flash to RAM with DMA0 and verify", |_| {
    // SAFETY: the only user of this buffer, from one shell thread.
    let dst = unsafe { &mut *core::ptr::addr_of_mut!(DMA_DST) };
    // 4 KiB into the image rather than address zero, which Rust treats
    // as null: still the image's own code.
    let src = unsafe { core::slice::from_raw_parts(0x0000_1000 as *const u32, dst.len()) };
    dst.fill(0);
    let t0 = ctimer::micros();
    let ok = dma::copy32(0, dst, src);
    let us = ctimer::micros().wrapping_sub(t0);
    if !ok {
        return kprintln!("dmatest: the transfer did not complete");
    }
    match (0..dst.len()).find(|&i| dst[i] != src[i]) {
        None => kprintln!("dmatest: {} bytes flash -> RAM in {us} us, every word matches: PASS", dst.len() * 4),
        Some(i) => kprintln!("dmatest: word {i} is {:#010x}, expected {:#010x}: FAIL", dst[i], src[i]),
    }
});

/// Put the chip's devices in the registry. Called once from
/// `platform_tasks`, before the board's own.
pub(crate) fn register() {
    // Latch why the part came up before anything else can reset it.
    let _ = wwdt::last_reset();
    let kept = rtc::init();
    if kept {
        kprintln!("rtc: count kept across the reset");
    }
    for d in [
        &CONSOLE_DEVICE,
        &CLK_DEVICE,
        &TIMER_DEVICE,
        &WDT_DEVICE,
        &RTC_DEVICE,
        &CRC_DEVICE,
        &RNG_DEVICE,
        &HASH_DEVICE,
        &ADC_DEVICE,
        &TEMP_DEVICE,
        &DMA_DEVICE,
    ] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
