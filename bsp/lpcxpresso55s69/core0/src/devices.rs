//! What this board puts in `/dev`.
//!
//! Every driver the board grows registers here so `ls /dev` has one
//! source and `cat /dev/<name>` reads it (ADR 0003).

use board_current as board;
use thyra_drivers::lpc55::{adc, crc, ctimer, dma, freqme, gpio, hashcrypt, i2c, iocon, pint, rng, rtc, sdif, spi, syscon, wwdt};
use thyra_drivers::sd::{CardError, SdCard};
use thyra_drivers::spinor::{self, BlockNor, SpiNor};
use thyra_hal::{BlockDevice, I2cBus, NoDevice, OutputPin, SpiBus};
use thyra_kernel::dev::LazyBlock;
use thyra_kernel::dev;
use thyra_kernel::kprintln;

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "Flexcomm 0 USART on P0.30/P0.29 via the LPC-Link2 VCP, 115200 8N1",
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
    info: "clock tree: SYSCON selectors, PLL0, and the frequency meter against the 16 MHz crystal",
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

// ---- hardware PWM on the first LED ------------------------------------------------

fn pwm_status() {
    let (timer, channel) = (board::PWM_LED_CTIMER as usize, board::PWM_LED_MATCH as usize);
    let (period, on, counting) = ctimer::pwm_state(timer, channel);
    if !counting {
        return kprintln!("  not running (`pwm <percent>` starts it on {})", board::LED_NAMES[0]);
    }
    kprintln!(
        "  CTIMER{timer} match {channel} on {}: {on} of {period} counts lit",
        board::LED_NAMES[0]
    );
    // Off the pad, whoever drives it: the duty the LED really sees,
    // the carrier as a frequency, and the longest dark stretch, which
    // is the one number an eye that sees blinking is complaining about.
    let pin = gpio::Pin::from_ref(board::LED_NODES[0].pin);
    let (mut low, mut edges, mut samples, mut low_run, mut worst_low) = (0u32, 0u32, 0u32, 0u32, 0u32);
    let mut last = pin.level();
    let start = thyra_kernel::timer::ticks();
    while thyra_kernel::timer::ticks().wrapping_sub(start) < 10 {
        let now = pin.level();
        if now != last {
            edges += 1;
            last = now;
        }
        if now {
            low_run = 0;
        } else {
            low += 1;
            low_run += 1;
            worst_low = worst_low.max(low_run);
        }
        samples += 1;
    }
    if samples == 0 {
        return;
    }
    kprintln!(
        "  pad measures {} % lit (low) at about {} Hz, longest dark stretch {} us",
        low * 100 / samples,
        edges * 10 / 2,
        (samples - low).min(worst_low.max(1)) as u64 * 100_000 / samples as u64
    );
}

static PWM_DEVICE: dev::Device = dev::Device {
    name: "pwm0",
    class: dev::Class::Other("pwm"),
    info: "CTIMER2 match 1 on P1.6 (the red LED); `pwm <percent>` sets the brightness",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(pwm_status),
};

thyra_cmd::command!("pwm", "pwm <0-100>: light the red LED from CTIMER2 at 20 kHz", |args| {
    let Ok(percent) = args.trim().parse::<u32>() else {
        return kprintln!("usage: pwm <0-100>   (state: cat /dev/pwm0)");
    };
    if percent > 100 {
        return kprintln!("usage: pwm <0-100>");
    }
    let (timer, channel) = (board::PWM_LED_CTIMER as usize, board::PWM_LED_MATCH as usize);
    let hz = crate::CPU_HZ.load(core::sync::atomic::Ordering::Relaxed);
    let period = ctimer::pwm_up(timer, channel, hz, 20_000);
    if period == 0 {
        return kprintln!("pwm: cannot make 20 kHz from this clock");
    }
    ctimer::pwm_duty(timer, channel, period * percent / 100);
    let pin = board::LED_NODES[0].pin;
    iocon::function(pin.port, pin.pin, board::PWM_LED_AF as u8);
    kprintln!("pwm: {} lit {percent} % from CTIMER{timer} match {channel}, {period} counts at 20 kHz", board::LED_NAMES[0]);
});

// ---- the sensor bus and what hangs on it -------------------------------------------

/// Flexcomm 4 as the sensor bus. The block is Flexcomm 4 by the
/// tree's address, which is what the driver indexes it by.
fn accel_bus() -> i2c::I2c {
    let index = (board::ACCEL_I2C.base - 0x4008_6000) / 0x1000;
    let bus = i2c::I2c::new(index);
    iocon::function_pull(board::ACCEL_SCL.port, board::ACCEL_SCL.pin, board::ACCEL_SCL.af, iocon::Pull::Up);
    iocon::function_pull(board::ACCEL_SDA.port, board::ACCEL_SDA.pin, board::ACCEL_SDA.af, iocon::Pull::Up);
    bus
}

/// `cat /dev/i2c4`: who answers on the bus.
fn i2c_status() {
    let mut bus = accel_bus();
    let mut found = 0;
    for addr in 0x08..0x78u8 {
        if bus.write(addr, &[]).is_ok() {
            kprintln!(
                "  {addr:#04x}{}",
                match addr {
                    0x1a => " (WM8904 audio codec)",
                    0x1c..=0x1f => " (accelerometer)",
                    _ => "",
                }
            );
            found += 1;
        }
    }
    kprintln!("  {found} device(s) answered on Flexcomm 4 at about 95 kHz");
}

static I2C_DEVICE: dev::Device = dev::Device {
    name: "i2c4",
    class: dev::Class::Other("i2c"),
    info: "Flexcomm 4 as an I2C master on P1.20/P1.21, the board's sensor bus",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(i2c_status),
};

// A scan is a test of the bus rather than a reading, so it also keeps
// the verb every other board has.
thyra_cmd::command!("i2cscan", "i2cscan: list the addresses that answer on the sensor bus", |_| {
    i2c_status();
});

/// The accelerometer: an NXP MMA8652-family part at one of 0x1C to
/// 0x1F (NXP's example probes all four), WHO_AM_I at 0x0D and the
/// three axes at 0x01 to 0x06 as 12-bit left-aligned values once
/// CTRL_REG1's ACTIVE bit is set. Which part answers is read from
/// WHO_AM_I rather than assumed.
fn accel_status() {
    const WHO_AM_I: u8 = 0x0D;
    const OUT_X_MSB: u8 = 0x01;
    const CTRL_REG1: u8 = 0x2A;
    let mut bus = accel_bus();
    let mut who = [0u8; 1];
    let Some(addr) = (0x1Cu8..=0x1F).find(|&a| bus.write_read(a, &[WHO_AM_I], &mut who).is_ok()) else {
        return kprintln!("  nothing answers at 0x1c to 0x1f");
    };
    let part = match who[0] {
        0x4A => "MMA8652",
        0x5A => "MMA8653",
        0x1A => "MMA8451",
        0x2A => "MMA8452",
        0x3A => "MMA8453",
        0xC7 => "FXOS8700",
        _ => "unknown part",
    };
    kprintln!("  {addr:#04x}: WHO_AM_I {:#04x} ({part})", who[0]);
    // Active, 800 Hz, normal mode; then a sample after it has had a
    // conversion's worth of time.
    if bus.write(addr, &[CTRL_REG1, 0x01]).is_err() {
        return kprintln!("  could not write CTRL_REG1");
    }
    thyra_kernel::sched::sleep_ms(5);
    let mut xyz = [0u8; 6];
    if bus.write_read(addr, &[OUT_X_MSB], &mut xyz).is_err() {
        return kprintln!("  could not read the axes");
    }
    let axis = |i: usize| (i16::from_be_bytes([xyz[i], xyz[i + 1]]) >> 4) as i32;
    // 12-bit at the default 2 g range: 1024 counts per g.
    let mg = |v: i32| v * 1000 / 1024;
    kprintln!(
        "  x {} mg, y {} mg, z {} mg (raw {} {} {}; 1 g on one axis means it is sitting still)",
        mg(axis(0)),
        mg(axis(2)),
        mg(axis(4)),
        axis(0),
        axis(2),
        axis(4)
    );
}

static ACCEL_DEVICE: dev::Device = dev::Device {
    name: "accel0",
    class: dev::Class::Other("sensor"),
    info: "the board's accelerometer on Flexcomm 4 (I2C), three axes in milli-g",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(accel_status),
};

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

// ---- the high-speed SPI and whatever flash hangs on it ---------------------------

/// The bus at `hz` in mode 0 with its three pins on the Flexcomm and
/// the chip select as a GPIO, idle high.
fn hs_spi_up(hz: u32) -> (spi::Spi, gpio::Output, u32) {
    let mut cs = gpio::Pin::from_ref(board::HS_SPI_NCS).into_output();
    cs.set_high();
    let (bus, hz) = spi::Spi::new(spi::HS_SPI, 0, hz);
    for p in [board::HS_SPI_SCK, board::HS_SPI_MOSI, board::HS_SPI_MISO] {
        iocon::function_pull(p.port, p.pin, p.af, iocon::Pull::Up);
    }
    (bus, cs, hz)
}

fn spi_status() {
    let (bus, _cs, hz) = hs_spi_up(12_000_000);
    kprintln!(
        "  Flexcomm 8 as a master at {} MHz, mode 0, {}",
        hz / 1_000_000,
        if bus.idle() { "idle" } else { "busy" }
    );
}

static SPI_DEVICE: dev::Device = dev::Device {
    name: "spi8",
    class: dev::Class::Other("spi"),
    info: "high-speed SPI (Flexcomm 8) on P1.2/P0.26/P1.3, chip select P1.1 as a GPIO",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(spi_status),
};

// Whether the bus clocks at all is a test, and one that needs nothing
// attached: a PINT channel pointed at the clock pad counts the edges
// the bus makes, eight rising per byte. The bus runs at 2 kHz for it,
// because the count is an interrupt per edge and at 12 MHz a byte's
// eight clocks fit inside one interrupt's latency and count as one.
thyra_cmd::command!("spitest", "spitest: clock 16 bytes out slowly and count the SCK edges with PINT", |_| {
    static CHANNEL: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
    let sck = board::HS_SPI_SCK;
    let ch = match CHANNEL.load(core::sync::atomic::Ordering::Acquire) {
        0 => match pint::claim() {
            Some(c) => {
                pint::attach(c, sck.port, sck.pin, pint::Edge::Rising);
                CHANNEL.store(c as u8 + 1, core::sync::atomic::Ordering::Release);
                c
            }
            None => return kprintln!("spitest: all eight PINT channels are taken"),
        },
        c => c as usize - 1,
    };
    let (mut bus, mut cs, hz) = hs_spi_up(2_000);
    let before = pint::edges(ch);
    let mut rx = [0u8; 16];
    cs.set_low();
    let r = bus.transfer(&[0x55u8; 16], &mut rx);
    cs.set_high();
    thyra_kernel::sched::sleep_ms(2);
    let seen = pint::edges(ch) - before;
    kprintln!(
        "spitest: 16 bytes at {} Hz, {seen} rising SCK edges seen on P{}.{} (128 expected), MISO read {:#04x}...: {}",
        hz,
        sck.port,
        sck.pin,
        rx[0],
        if r.is_ok() && seen == 128 { "PASS" } else { "FAIL" }
    );
});

type Nor = BlockNor<spi::Spi, gpio::Output>;
static NOR_SCRATCH: spinor::Scratch = spinor::Scratch::new();

fn flash_up() -> Result<Nor, NoDevice> {
    let (bus, cs, _) = hs_spi_up(12_000_000);
    let (nor, _id) = SpiNor::probe(bus, cs).ok_or(NoDevice)?;
    Ok(BlockNor::new(nor, &NOR_SCRATCH))
}

static FLASH: LazyBlock<Nor, NoDevice> = LazyBlock::new(flash_up);

/// Whatever NOR answers a JEDEC id on the bus; nothing is on the board
/// itself, so this is the header's business.
fn flash_status() {
    let r = FLASH.with(|f| {
        let id = f.nor().jedec_id();
        kprintln!("  jedec {:02x} {:02x} {:02x}: {} KiB", id[0], id[1], id[2], (1usize << id[2]) / 1024);
        Ok(())
    });
    if r.is_err() {
        kprintln!("  no NOR answers on the high-speed SPI (nothing on the header?)");
    }
}

static FLASH_DEVICE: dev::Device = dev::Device {
    name: "flash0",
    class: dev::Class::Block,
    info: "a SPI NOR on the high-speed SPI header, if one is attached (JEDEC probed)",
    block: Some(&FLASH),
    flash: Some(&FLASH),
    reserved: 0,
    status: Some(flash_status),
};

// ---- the microSD slot -------------------------------------------------------------

type Card = SdCard<sdif::Sdif>;
type CardErr = CardError<sdif::Error>;

/// Pins onto the host, then the shared identification flow.
fn sd_up() -> Result<Card, CardErr> {
    for p in [
        board::SD_CLK,
        board::SD_CMD,
        board::SD_D0,
        board::SD_D1,
        board::SD_D2,
        board::SD_D3,
        board::SD_CD,
        board::SD_POW,
        board::SD_WP,
    ] {
        iocon::function_pull(p.port, p.pin, p.af, iocon::Pull::Up);
    }
    if !sdif::card_present() {
        // The host's own detect line: an empty slot is a timeout in
        // the shared vocabulary, nothing completed.
        return Err(CardError::Host(sdif::Error::Timeout));
    }
    SdCard::identify(sdif::Sdif::new())
}

static SD: LazyBlock<Card, CardErr> = LazyBlock::new(sd_up);

fn sd_status() {
    // The detect line needs its pin on the host's function first.
    iocon::function_pull(board::SD_CD.port, board::SD_CD.pin, board::SD_CD.af, iocon::Pull::Up);
    syscon::enable(syscon::SDIO);
    if !sdif::card_present() {
        return kprintln!("  no card in the slot (CDETECT high)");
    }
    kprintln!(
        "  card present{}",
        if sdif::write_protected() { ", write-protected" } else { "" }
    );
    let r = SD.with(|card| {
        let blocks = card.blocks();
        kprintln!("  identified: {blocks} blocks of 512 bytes, {} MiB", blocks as u64 / 2048);
        Ok(())
    });
    if let Err(e) = r {
        kprintln!("  identification failed: {e:?}");
    }
}

static SD_DEVICE: dev::Device = dev::Device {
    name: "sd0",
    class: dev::Class::Block,
    info: "microSD slot on the SD/MMC host, 1-bit, CPU-driven FIFO",
    block: Some(&SD),
    flash: None,
    reserved: 0,
    status: Some(sd_status),
};

// ---- pin interrupts --------------------------------------------------------------

// Whether an edge on a pad reaches a task is a test, so it keeps a
// verb. The pad is the first LED's, driven by this command itself:
// PINT watches the pad whatever its function, so a channel pointed at
// an output sees the edges the output makes, and no finger is needed.
thyra_cmd::command!("pinttest", "pinttest: toggle an LED pad and count the edges PINT sees", |_| {
    static CHANNEL: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
    let node = board::LED_NODES[0];
    let ch = match CHANNEL.load(core::sync::atomic::Ordering::Acquire) {
        0 => match pint::claim() {
            Some(c) => {
                pint::attach(c, node.pin.port, node.pin.pin, pint::Edge::Both);
                CHANNEL.store(c as u8 + 1, core::sync::atomic::Ordering::Release);
                c
            }
            None => return kprintln!("pinttest: all eight PINT channels are taken"),
        },
        c => c as usize - 1,
    };
    let mut led = gpio::Pin::new(node.pin.port, node.pin.pin).into_output();
    let before = pint::edges(ch);
    for _ in 0..3 {
        led.toggle();
        thyra_kernel::sched::sleep_ms(50);
        led.toggle();
        thyra_kernel::sched::sleep_ms(50);
    }
    let seen = pint::edges(ch) - before;
    kprintln!(
        "pinttest: channel {ch} on P{}.{} ({}), 6 edges made, {seen} seen: {}",
        node.pin.port,
        node.pin.pin,
        board::LED_NAMES[0],
        if seen == 6 { "PASS" } else { "FAIL" }
    );
    // And the parking path: an edge made after a task waits for one.
    static WAITER: thyra_kernel::task::Task<1024> = thyra_kernel::task::Task::new();
    static WOKE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    fn waiter() {
        let ch = CHANNEL.load(core::sync::atomic::Ordering::Acquire) as usize - 1;
        pint::wait(ch);
        WOKE.store(true, core::sync::atomic::Ordering::Release);
    }
    WOKE.store(false, core::sync::atomic::Ordering::Release);
    let Ok(id) = WAITER.spawn("pint-wait", 3, waiter) else {
        return kprintln!("pinttest: could not spawn the waiter");
    };
    thyra_kernel::sched::sleep_ms(20);
    let slept = !WOKE.load(core::sync::atomic::Ordering::Acquire);
    led.toggle();
    thyra_kernel::sched::sleep_ms(20);
    let woke = WOKE.load(core::sync::atomic::Ordering::Acquire);
    kprintln!(
        "pinttest: waiter {} before the edge and {} after it: {}",
        if slept { "parked" } else { "ran" },
        if woke { "woke" } else { "still parked" },
        if slept && woke { "PASS" } else { "FAIL" }
    );
    if !woke {
        let _ = thyra_kernel::sched::kill(id);
    }
    thyra_kernel::sched::join(id);
    WAITER.release();
    led.set_high(); // LED off (active-low)
});

/// Put this board's devices in the registry. Called once from
/// `platform_tasks`, in every image.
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
        &PWM_DEVICE,
        &I2C_DEVICE,
        &ACCEL_DEVICE,
        &CRC_DEVICE,
        &RNG_DEVICE,
        &HASH_DEVICE,
        &ADC_DEVICE,
        &TEMP_DEVICE,
        &DMA_DEVICE,
        &SPI_DEVICE,
        &FLASH_DEVICE,
        &SD_DEVICE,
    ] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
