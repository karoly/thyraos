//! What this board puts in `/dev`.
//!
//! Every driver the board grows registers here so `ls /dev` has one
//! source and `cat /dev/<name>` reads it (ADR 0003).

use board_current as board;
use thyra_drivers::mcxn::{ctimer, freqme, rtc, syscon, wwdt};
use thyra_kernel::dev;
use thyra_kernel::kprintln;

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "LP_FLEXCOMM 4 LPUART on P1.8/P1.9 via the MCU-Link VCP, 115200 8N1",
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
    info: "clock tree: the SCG's selectors, PLL0, the SPC's regulator levels, and the frequency meter against the 24 MHz crystal",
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
    info: "microsecond timebase on CTIMER0 from FRO12M, 32-bit and wrapping",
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
    info: "windowed watchdog on the 1 MHz clock / 4; cannot be disarmed once armed",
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
    info: "calendar in the VBAT domain (survives reset; `date` sets it)",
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

pub fn register() {
    // Latch why the part came up before anything else can reset it.
    let _ = wwdt::last_reset();
    if rtc::init() {
        kprintln!("rtc: calendar kept across the reset");
    }
    for d in [&CONSOLE_DEVICE, &CLK_DEVICE, &TIMER_DEVICE, &WDT_DEVICE, &RTC_DEVICE] {
        if !dev::register(d) {
            kprintln!("dev: no slot for {}", d.name);
        }
    }
}
