//! What the chip puts in `/dev` on any board that carries it: the
//! calendar, the die temperature, the timebase, the CRC engine, the
//! CAN nodes, the watchdog and the DMA controller. What a board adds
//! on top (its storage, its LED's PWM, its free pins) is the board's
//! own `devices.rs`, reached as `board::devices`. This is platform
//! bring-up, not example code: it runs in every image.
//!
//! [`register`] is called from the platform's `platform_tasks`. What
//! each device is doing is read with `cat /dev/<name>`, through the
//! `status` hooks below. See ADR 0003.

use board_current as board;
use thyra_kernel::dev;
use thyra_kernel::kprintln;

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "USIC0_CH0 on the board's console pins, 115200 8N1",
    node: Some(board::CONSOLE_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

// ---- the calendar (RTC, in the hibernate domain) ----------------------------
// A system reset does not touch the hibernate domain, so this keeps
// counting across resets and reflashes. `cat /dev/rtc0` says so: a
// board that has been told the time once reports it still ticking
// after the next flash, which is the whole proof that the domain
// survives.

/// The calendar, read with `cat /dev/rtc0` and set with `date`.
fn rtc_status() {
    use thyra_drivers::xmc4::rtc;
    let Some((source, kept)) = rtc::init() else {
        return kprintln!("  the hibernate domain does not answer");
    };
    let (h, mi, s, y, mo, d) = rtc::now();
    kprintln!("  {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}");
    kprintln!(
        "  {}, {}",
        match source {
            rtc::Source::Osi => "internal 32.768 kHz oscillator, about 1 % off",
            rtc::Source::Ulp => "32.768 kHz crystal",
        },
        if kept { "kept running across the last reset" } else { "started this boot" },
    );
    if rtc::view_frozen() {
        kprintln!("  the reading above is FROZEN (a pending TIM0 mirror write); reset clears it");
    }
}

static RTC_DEVICE: dev::Device = dev::Device {
    name: "rtc0",
    class: dev::Class::Other("rtc"),
    info: "calendar in the hibernate domain (survives reset; `date` or `ntp` sets it)",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(rtc_status),
};

// ---- the rest of the silicon this board drives -------------------------------
// Each of these had a command of its own that did nothing but print
// what it read, which is the pattern ADR 0003 retires. They are
// devices: they exist, they came up, and they have state worth
// reading, so they belong in `/dev` next to the storage.

/// The die temperature sensor in the SCU.
fn temp_status() {
    match thyra_drivers::xmc4::dts::measure() {
        None => kprintln!("  measurement timed out"),
        Some((raw, milli_c)) => kprintln!(
            "  {}.{:02} degC (raw {raw})",
            milli_c / 1000,
            (milli_c % 1000).unsigned_abs() / 10
        ),
    }
}

static TEMP_DEVICE: dev::Device = dev::Device {
    name: "temp0",
    class: dev::Class::Other("sensor"),
    info: "die temperature sensor (SCU DTS), (RESULT - 605) / 2.05 degC",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(temp_status),
};

/// The microsecond timebase every measurement on this board is against.
fn timer_status() {
    use thyra_drivers::xmc4::ccu4;
    kprintln!("  {} us since boot", ccu4::micros());

    // Checked against the kernel's tick, which comes from SysTick on
    // the PLL: every measurement on this board is quoted in these
    // microseconds, so a wrong scale would be wrong everywhere at once.
    //
    // Polled rather than slept through. The counter underneath is 16
    // bits and `micros` extends it in software by noticing wraps as it
    // is called, so a caller that goes quiet for more than 65 ms loses
    // one. Sleeping through the window here reported the timebase as
    // 176 times too slow, which was this check being wrong rather than
    // the clock.
    let t0 = ccu4::micros();
    let start = thyra_kernel::timer::ticks();
    while thyra_kernel::timer::ticks().wrapping_sub(start) < 20 {
        core::hint::black_box(ccu4::micros());
    }
    let elapsed = ccu4::micros().wrapping_sub(t0);
    if elapsed == 0 {
        return kprintln!("  WARNING not advancing (is the CCU clock domain gated?)");
    }
    let err = (elapsed as i64 - 200_000) * 100 / 200_000;
    kprintln!(
        "  {elapsed} us across 200 ms of kernel ticks ({}{} %)",
        if err > 0 { "+" } else { "" },
        err
    );
}

static TIMER_DEVICE: dev::Device = dev::Device {
    name: "timer0",
    class: dev::Class::Other("timer"),
    info: "microsecond timebase on CCU4 slice 0, 32-bit and wrapping",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(timer_status),
};

/// The CRC engine. `crc` stays a command because it cross-checks the
/// hardware against a software implementation, which is a test rather
/// than a reading; this says the engine is there and answering.
fn crc_status() {
    let mut c = thyra_drivers::xmc4::fce::Crc::new();
    // A fixed vector, so the number below is a constant this board
    // either reproduces or does not.
    let hw = c.checksum(&[0x1234_5678u32, 0x9ABC_DEF0, 0xDEAD_BEEF, 0xC0FF_EE00]);
    kprintln!(
        "  CRC-32/MPEG-2, test vector {hw:#010x} ({})",
        if hw == 0x2496_4540 { "as expected" } else { "NOT the expected 0x24964540" }
    );
}

static CRC_DEVICE: dev::Device = dev::Device {
    name: "crc0",
    class: dev::Class::Other("crypto"),
    info: "FCE CRC-32/MPEG-2 engine (`crc` cross-checks it against software)",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(crc_status),
};

// ---- CAN ---------------------------------------------------------------------
// The controller is on the board; whether anything is plugged into its
// header is not knowable from here, so the entry reports the node and
// `cantest` proves the controller in internal loopback, which needs no
// transceiver and no partner.

fn can_status() {
    use thyra_drivers::xmc4::can;
    let (tx, rx, lec) = can::node_status();
    kprintln!(
        "  node 0 {}, node 1 {}, last error code {lec}",
        if tx { "has transmitted" } else { "nothing transmitted" },
        if rx { "has received" } else { "nothing received" },
    );
}

static CAN_DEVICE: dev::Device = dev::Device {
    name: "can0",
    class: dev::Class::Other("can"),
    info: "MultiCAN+ nodes 0 and 1 (`cantest` runs a frame between them in loopback)",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(can_status),
};

// A frame either comes back byte for byte or it does not, so this is a
// test and keeps a verb.
thyra_cmd::command!("cantest", "cantest: send a frame through CAN loopback and check it", |_| {
    use thyra_drivers::xmc4::can;
    const SENT: [u8; 8] = [0xC5, 0x01, 0x02, 0x03, 0xFE, 0xED, 0xBE, 0xEF];
    if !can::loopback_up(board::PERIPH_HZ, 0x123) {
        return kprintln!("cantest: the controller did not come up");
    }
    match can::loopback_frame(&SENT) {
        None => {
            let (tx, rx, lec) = can::node_status();
            kprintln!("cantest: no frame came back (tx {tx}, rx {rx}, last error {lec}): FAIL");
        }
        Some((got, len)) => {
            let ok = len == SENT.len() && got == SENT;
            kprintln!("cantest: sent {SENT:02x?}");
            kprintln!("cantest: got  {:02x?} ({len} bytes)", &got[..len.min(8)]);
            kprintln!("cantest: {}", if ok { "identical: PASS" } else { "MISMATCH: FAIL" });
        }
    }
});

// ---- the watchdog, and why the part last reset -------------------------------
// One entry, because they are two halves of one question: the watchdog
// exists to cause a reset, and the reset status is the only proof it
// did. `wdg bite` is the action that closes the loop.

fn wdt_status() {
    use thyra_drivers::xmc4::wdt;
    let (raw, why) = wdt::last_reset();
    kprintln!("  last reset: {why} (RSTSTAT {raw:#04x})");
    if wdt::armed() {
        // The counter is already running, so measuring costs nothing
        // beyond the sample window and gives real milliseconds.
        let hz = wdt::measure_hz().max(1000);
        let (now, bound) = wdt::count();
        kprintln!(
            "  armed, {} ms into a {} ms window (fWDT measured {}.{:02} MHz)",
            now / (hz / 1000),
            bound / (hz / 1000),
            hz / 1_000_000,
            (hz % 1_000_000) / 10_000,
        );
    } else {
        kprintln!("  not armed (`wdg bite` arms it and lets it expire)");
    }
}

static WDT_DEVICE: dev::Device = dev::Device {
    name: "wdt0",
    class: dev::Class::Other("watchdog"),
    info: "window watchdog on fWDT, an oscillator independent of the PLL",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(wdt_status),
};

// Arming a watchdog nothing services is a deliberate reset, so it is a
// verb, and the only one this block needs: once armed it cannot be
// disarmed by software, so there is no `wdg off` to offer.
thyra_cmd::command!("wdg", "wdg bite [ms]: arm the watchdog and let it reset the board", |args| {
    use thyra_drivers::xmc4::wdt;
    let mut it = args.split_whitespace();
    if it.next() != Some("bite") {
        return kprintln!("usage: wdg bite [ms]   (state: cat /dev/wdt0)");
    }
    let ms: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(2000);
    if !wdt::arm(ms) {
        return kprintln!("wdg: {ms} ms does not fit the counter");
    }
    kprintln!("wdg: armed for {ms} ms and servicing nobody; the board resets shortly.");
    kprintln!("wdg: `cat /dev/wdt0` after it comes back should say the watchdog did it.");
});

// ---- the DMA controller ------------------------------------------------------

/// The destination for `dmatest`. Static because the transfer needs a
/// fixed address the controller can reach, and 1 KiB is what this
/// board's remaining RAM can spare.
static mut DMA_DST: [u32; 256] = [0; 256];

fn dma_status() {
    use thyra_drivers::xmc4::gpdma;
    gpdma::init();
    kprintln!(
        "  GPDMA0, 8 channels, {}",
        if gpdma::enabled() { "enabled" } else { "NOT enabled (clock or reset?)" }
    );
}

static DMA_DEVICE: dev::Device = dev::Device {
    name: "dma0",
    class: dev::Class::Other("dma"),
    info: "GPDMA0, 8-channel DesignWare controller (`dmatest` exercises it)",
    node: None,
    block: None,
    flash: None,
    reserved: 0,
    status: Some(dma_status),
};

// A transfer either moves the right bytes or it does not, so this is a
// test and keeps a verb. The source is the image's own flash: it is
// real data at a known address, needs no second RAM buffer on a board
// that has none to spare, and the CPU can read the same words back to
// say whether the controller agreed.
thyra_cmd::command!("dmatest", "dmatest: copy flash to RAM with GPDMA0 and verify", |_| {
    use thyra_drivers::xmc4::{ccu4, gpdma};
    const SRC: usize = 0x0C00_0000; // the cached flash alias, where the image lives
    // SAFETY: the only user of this buffer, from one shell thread.
    let dst = unsafe { &mut *core::ptr::addr_of_mut!(DMA_DST) };
    let src = unsafe { core::slice::from_raw_parts(SRC as *const u32, dst.len()) };

    dst.fill(0);
    let t0 = ccu4::micros();
    let ok = gpdma::copy32(dst, src);
    let us = ccu4::micros().wrapping_sub(t0);
    if !ok {
        return kprintln!("dmatest: the transfer did not complete");
    }
    // Compare against what the CPU reads from the same place: the point
    // is whether the controller moved the right words, not whether the
    // buffer is non-zero.
    let mismatch = (0..dst.len()).find(|&i| dst[i] != src[i]);
    match mismatch {
        None => kprintln!(
            "dmatest: {} bytes flash -> RAM in {us} us, every word matches: PASS",
            dst.len() * 4
        ),
        Some(i) => kprintln!(
            "dmatest: word {i} is {:#010x}, expected {:#010x}: FAIL",
            dst[i], src[i]
        ),
    }
});

// Setting the clock is an action, so it keeps a verb; reading it is
// `cat /dev/rtc0`. `ntp` sets the same calendar from the network.
thyra_cmd::command!(
    "date",
    "date [YYYY-MM-DD] [HH:MM:SS]: set the calendar (read it with cat /dev/rtc0)",
    |args| {
        use thyra_drivers::xmc4::rtc;
        if rtc::init().is_none() {
            return kprintln!("date: the hibernate domain does not answer");
        }
        let mut set_any = false;
        for field in args.split_whitespace() {
            if let Some((y, rest)) = field.split_once('-') {
                let Some((mo, d)) = rest.split_once('-') else {
                    return kprintln!("date: want YYYY-MM-DD");
                };
                match (y.parse(), mo.parse(), d.parse()) {
                    (Ok(y @ 2000..=2199), Ok(mo @ 1..=12), Ok(d @ 1..=31)) => {
                        if !rtc::set_ymd(y, mo, d) {
                            return kprintln!("date: the calendar did not take the date");
                        }
                        set_any = true;
                    }
                    _ => return kprintln!("date: {field} is not a date in range"),
                }
            } else if let Some((h, rest)) = field.split_once(':') {
                let Some((mi, s)) = rest.split_once(':') else {
                    return kprintln!("date: want HH:MM:SS");
                };
                match (h.parse(), mi.parse(), s.parse()) {
                    (Ok(h @ 0..24), Ok(mi @ 0..60), Ok(s @ 0..60)) => {
                        if !rtc::set_hms(h, mi, s) {
                            return kprintln!("date: the calendar did not take the time");
                        }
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
        rtc_status();
    }
);

/// Put the chip's devices in the registry. Called once from the
/// platform's `platform_tasks`, before the board's own.
pub fn register() {
    // Latch why the part came up before anything else can reset it.
    // RSTSTAT accumulates until something clears it, so a board that
    // is never asked keeps every cause since power-on at once, and the
    // answer to "why did it just reboot" gets less useful with age.
    let _ = thyra_drivers::xmc4::wdt::last_reset();

    for d in [
        &CONSOLE_DEVICE,
        &RTC_DEVICE,
        &TEMP_DEVICE,
        &TIMER_DEVICE,
        &CRC_DEVICE,
        &DMA_DEVICE,
        &WDT_DEVICE,
        &CAN_DEVICE,
    ] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
