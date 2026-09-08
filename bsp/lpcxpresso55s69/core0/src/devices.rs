//! What this board puts in `/dev`.
//!
//! Every driver the board grows registers here so `ls /dev` has one
//! source and `cat /dev/<name>` reads it (ADR 0003).

use board_current as board;
use thyra_drivers::lpc55::{ctimer, freqme, gpio, iocon, pint, rtc, syscon, wwdt};
use thyra_hal::OutputPin;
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
        thyra_kernel::sched::kill(id);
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
    for d in [&CONSOLE_DEVICE, &CLK_DEVICE, &TIMER_DEVICE, &WDT_DEVICE, &RTC_DEVICE, &PWM_DEVICE] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
