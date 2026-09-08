//! Storage bring-up for the Relax Kit: the microSD slot and the
//! on-board QSPI NOR, registered into the kernel device registry so
//! the platform's `/dev` and `mount`/`cp` see them. This is platform
//! bring-up, not example code: it runs in every image (application or
//! examples), which is what lets a bare application build have a
//! usable `/dev`, `/mnt`, and disk-loaded programs.
//!
//! [`register`] is called from the platform's `platform_tasks`. What
//! each device is doing is read with `cat /dev/<name>`, through the
//! `status` hooks below; `sddiag` stays a command because it is a
//! soak that hammers the card, not a reading. See ADR 0003.

use board_current as board;
use thyra_drivers::sd::{CardError, SdCard};
use thyra_drivers::spinor::{self, BlockNor, SpiNor};
use thyra_drivers::xmc4::usic_spi::UsicSpi;
use thyra_drivers::xmc4::{gpio, sdmmc};
use thyra_hal::{NoDevice, OutputPin};
use thyra_kernel::dev::{self, Block, LazyBlock};
use thyra_kernel::kprintln;

// ---- microSD slot ----------------------------------------------------------

/// The microSD: the card protocol from `thyra_drivers::sd` over this
/// board's SDHCI host.
type SdDev = SdCard<sdmmc::Sdmmc>;
type SdErr = CardError<sdmmc::Error>;

fn sd_up() -> Result<SdDev, SdErr> {
    for p in board::SD_PINS {
        gpio::Pin::from_ref(p).hardware_control();
    }
    SdCard::identify(sdmmc::Sdmmc)
}

/// Write policy comes from the board tree (`thyra,read-only` on the
/// sdmmc node): this board declares the slot read-only, since the card
/// in it is the user's own. The handle refuses writes with Nack, which
/// the shell reports as "device is read-only".
static SD: LazyBlock<SdDev, SdErr> = LazyBlock::with_policy(sd_up, board::SDMMC_READ_ONLY);

static SD_DEVICE: dev::Device = dev::Device {
    name: "sd0",
    class: dev::Class::Block,
    info: if board::SDMMC_READ_ONLY {
        "microSD slot on SDMMC (1-bit, 24 MHz, read-only by board policy)"
    } else {
        "microSD slot on SDMMC (1-bit, 24 MHz)"
    },
    block: Some(&SD),
    flash: None,
    reserved: 0,
    status: Some(sd_status),
};
static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "USIC0_CH0 via J-Link VCP, 115200 8N1",
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

/// The card that is actually in the slot, which is the one thing about
/// this device that no `info` line can know: an empty slot and a card
/// that will not identify read the same from outside.
fn sd_status() {
    match SD.with(|c| Ok((c.name(), c.capacity_blocks(), c.block_addressed()))) {
        Err(_) => kprintln!("  no card answered (slot empty?)"),
        Ok((name, cap, ccs)) => kprintln!(
            "  '{}' {} MiB ({}, 24 MHz, 1-bit)",
            core::str::from_utf8(&name).unwrap_or("?????").trim(),
            cap / 2048,
            if ccs { "SDHC/SDXC" } else { "SDSC" },
        ),
    }
}

thyra_cmd::command!("sddiag", "sddiag [blocks]: bulk-read soak with progress", |args| {
    let count: u32 = args.trim().parse().unwrap_or(1024);
    let mut buf = [0u8; 512];
    let mut sum: u32 = 0x811c_9dc5;
    for lba in 0..count {
        if let Err(e) = SD.read(lba, &mut buf) {
            let (ps, norm, err, clk) = sdmmc::regs();
            kprintln!("sddiag: block {lba} failed ({e:?})");
            return kprintln!(
                "  present {ps:#010x} int {norm:#06x} err {err:#06x} clk {clk:#06x}"
            );
        }
        for &b in &buf {
            sum = (sum ^ b as u32).wrapping_mul(0x0100_0193);
        }
        if lba % 256 == 255 {
            kprintln!("  {} blocks ok", lba + 1);
        }
    }
    kprintln!("sddiag: {count} blocks, fnv1a {sum:#010x}");
});

// ---- on-board QSPI NOR flash -----------------------------------------------
// The 32-Mbit N25Q032A behind USIC2_CH1 (board manual Table 8); the one
// storage device on this board that is OURS to write, unlike the microSD
// policy above. Plain-SPI mode 3 at ~12 MHz, chip select and the
// WP#/HOLD# straps as GPIOs.

type Nor = BlockNor<UsicSpi, gpio::Output>;

/// The rewrite scratch, a static by [`spinor::Scratch`]'s rule.
static QSCRATCH: spinor::Scratch = spinor::Scratch::new();

fn qflash_up() -> Result<Nor, NoDevice> {
    for p in [board::QSPI_NCS, board::QSPI_WP, board::QSPI_HOLD] {
        gpio::Pin::from_ref(p).into_output().set_high();
    }
    for p in [board::QSPI_CLK, board::QSPI_MOSI] {
        let pin = gpio::Pin::from_ref(p);
        pin.output_strength(1); // strong, medium edge
        pin.set_mode(gpio::Mode::Alt(p.af));
    }
    gpio::Pin::from_ref(board::QSPI_MISO).set_mode(gpio::Mode::InputTristate);
    thyra_drivers::xmc4::scu::enable_set1(thyra_drivers::xmc4::scu::PERIPH1_USIC2);
    // SAFETY: clock and reset handled the line above; the board tree
    // owns the base address.
    let bus = unsafe { UsicSpi::new(board::QSPI.base) };
    let hz = match thyra_kernel::measure_cpu_hz() {
        0 => 144_000_000,
        h => h,
    };
    bus.init(hz, 12_000_000, board::QSPI_DX0_SOURCE);
    let cs = gpio::Pin::from_ref(board::QSPI_NCS).into_output();
    let (nor, _id) = SpiNor::probe(bus, cs).ok_or(NoDevice)?;
    Ok(BlockNor::new(nor, &QSCRATCH))
}

static FLASH: LazyBlock<Nor, NoDevice> = LazyBlock::new(qflash_up);

static QFLASH_DEVICE: dev::Device = dev::Device {
    name: "flash0",
    class: dev::Class::Block,
    info: "4 MiB N25Q032A NOR on USIC2_CH1 (SPI mode 3, 12 MHz)",
    block: Some(&FLASH),
    flash: Some(&FLASH),
    reserved: 0,
    status: Some(flash_status),
};

/// The identity the part itself answers with. The `info` line says
/// what this board is supposed to have; this says what replied, and
/// the two disagreeing is the whole point of asking.
fn flash_status() {
    let r = FLASH.with(|f| {
        let id = f.nor().jedec_id();
        kprintln!(
            "  jedec {:02x} {:02x} {:02x}: {} KiB{}",
            id[0],
            id[1],
            id[2],
            (1usize << id[2]) / 1024,
            if id == [0x20, 0xBA, 0x16] { " (Micron N25Q032A)" } else { "" },
        );
        Ok(())
    });
    if r.is_err() {
        kprintln!("  no response (the bus floats)");
    }
}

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
    block: None,
    flash: None,
    reserved: 0,
    status: Some(crc_status),
};

// ---- hardware PWM on LED1 ----------------------------------------------------
// P5.9 carries LED1 and is CCU80.OUT20 on ALT3, which is slice 2's
// first output, so the brightness can come from the timer rather than
// from the CPU toggling a pin.

/// LED1 is on CCU80 slice 2.
const PWM_SLICE: usize = 2;

fn pwm_status() {
    use thyra_drivers::xmc4::{ccu8, gpio, pins};
    // From the slice itself, not from a note the `pwm` command left:
    // the breathe demo drives the same slice without going through
    // that command, and an entry that reported it idle while the LED
    // was visibly pulsing would be the registry lying.
    let period = ccu8::period(PWM_SLICE) as u32;
    if period == 0 {
        return kprintln!("  not running (`pwm <percent>` starts it on LED1)");
    }
    // Two reads: a period that does not move is a slice with no clock,
    // which looks identical to one that is simply idle.
    let a = ccu8::timer(PWM_SLICE);
    let b = ccu8::timer(PWM_SLICE);
    kprintln!(
        "  slice {PWM_SLICE} driving LED1 (P5.9), period {period} counts, timer {a}{}",
        if a == b { " (NOT counting)" } else { "" }
    );

    // What the pin is actually doing, sampled off the pad. `Pn_IN`
    // follows the pad whoever drives it, so this measures the duty the
    // LED really sees rather than the number that was asked for. It is
    // the only check here that would notice a slice configured
    // perfectly and routed to the wrong pin.
    let pin = gpio::Pin::from_ref(pins::p5(9));
    let mut high = 0u32;
    let mut edges = 0u32;
    let mut samples = 0u32;
    // The longest unbroken stretch of "off". At 20 kHz nothing can be
    // dark for more than one period, 50 us, whatever the duty; an eye
    // that sees blinking is seeing something darker for far longer,
    // and averages and edge counts both hide that.
    let mut low_run = 0u32;
    let mut worst_low = 0u32;
    let mut last = pin.level();
    // Sampled across a known number of kernel ticks, so the edge count
    // is a frequency and not just a number. 10 ticks is 100 ms.
    let start = thyra_kernel::timer::ticks();
    while thyra_kernel::timer::ticks().wrapping_sub(start) < 10 {
        let now = pin.level();
        if now != last {
            edges += 1;
            last = now;
        }
        if now {
            high += 1;
            low_run = 0;
        } else {
            low_run += 1;
            worst_low = worst_low.max(low_run);
        }
        samples += 1;
    }
    if samples == 0 {
        return;
    }
    // Two edges per period, over 100 ms.
    kprintln!(
        "  pad measures {} % high at about {} Hz",
        high * 100 / samples,
        edges * 10 / 2
    );
    kprintln!(
        "  longest dark stretch {} us (one period is {} us)",
        worst_low as u64 * 100_000 / samples as u64,
        if edges > 0 { 2_000_000 / (edges * 10) } else { 0 },
    );
}

static PWM_DEVICE: dev::Device = dev::Device {
    name: "pwm0",
    class: dev::Class::Other("pwm"),
    info: "CCU80 slice 2 on P5.9 (LED1); `pwm <percent>` sets the brightness",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(pwm_status),
};

thyra_cmd::command!("pwm", "pwm <0-100> | pwm raw <counts>: drive LED1 from CCU80", |args| {
    use thyra_drivers::xmc4::{ccu8, gpio, pins};
    let args = args.trim();
    // `raw <counts>` asks for an on-time in timer counts rather than
    // per cent, which is how a single-count pulse gets looked at.
    let raw = args.strip_prefix("raw ").and_then(|n| n.trim().parse::<u32>().ok());
    let percent = match raw {
        Some(_) => 0,
        None => match args.parse::<u32>() {
            Ok(p) if p <= 100 => p,
            _ => return kprintln!("usage: pwm <0-100> | pwm raw <counts>   (state: cat /dev/pwm0)"),
        },
    };

    // The clock the board actually configured, not `measure_cpu_hz`:
    // that reads 0 until the calibration task has finished a couple of
    // seconds into the boot, and a zero clock makes every period come
    // out zero.
    let module_hz = crate::CPU_HZ.load(core::sync::atomic::Ordering::Relaxed);
    let period = ccu8::pwm_up(PWM_SLICE, module_hz, 20_000);
    if period == 0 {
        return kprintln!("pwm: cannot make 20 kHz from this clock");
    }
    let on = match raw {
        Some(counts) => counts.min(period as u32) as u16,
        None => (period as u32 * percent / 100) as u16,
    };
    ccu8::duty(PWM_SLICE, period, on);
    // The pin last, so the LED never shows an unconfigured slice.
    gpio::Pin::from_ref(pins::p5(9).af(3)).set_mode(gpio::Mode::Alt(3));
    kprintln!("pwm: LED1 on for {on} of {period} counts from CCU80 slice {PWM_SLICE}, 20 kHz");
});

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

// A self-test rather than a device: the ERU is an interrupt router,
// with no state of its own worth reading. P1.0 is free on this board
// and reaches ERU0 channel 3 as input B0, so driving it as an output
// and watching the same pad is a complete proof with nothing wired.
thyra_cmd::command!("erutest", "erutest: prove ERU0 sees an edge on a pin", |_| {
    use thyra_drivers::xmc4::{eru, gpio, pins};
    use thyra_hal::OutputPin;

    let mut pin = gpio::Pin::from_ref(pins::p1(0)).into_output();
    pin.set_low();
    eru::watch(3, eru::Input::B0, eru::Edge::Rising);
    eru::clear(3);
    if eru::fired(3) {
        return kprintln!("erutest: the flag will not clear: FAIL");
    }

    pin.set_high();
    // The edge is combinational, but give the flag a moment rather
    // than assuming the read beats it.
    for _ in 0..1000 {
        if eru::fired(3) {
            break;
        }
    }
    if !eru::fired(3) {
        return kprintln!("erutest: no rising edge seen on P1.0: FAIL");
    }

    // And that it only fires on the edge asked for: clearing while the
    // pin stays high must not set it again.
    eru::clear(3);
    let stuck = eru::fired(3);
    pin.set_low();
    kprintln!(
        "erutest: rising edge on P1.0 latched by ERU0 channel 3{}: {}",
        if stuck { ", but the level re-triggers it" } else { "" },
        if stuck { "FAIL" } else { "PASS" }
    );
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

/// Put this board's devices in the registry. Called once from the
/// platform's `platform_tasks`, in every image.
pub fn register() {
    // Latch why the part came up before anything else can reset it.
    // RSTSTAT accumulates until something clears it, so a board that
    // is never asked keeps every cause since power-on at once, and the
    // answer to "why did it just reboot" gets less useful with age.
    let _ = thyra_drivers::xmc4::wdt::last_reset();

    for d in [
        &SD_DEVICE,
        &QFLASH_DEVICE,
        &CONSOLE_DEVICE,
        &RTC_DEVICE,
        &TEMP_DEVICE,
        &TIMER_DEVICE,
        &CRC_DEVICE,
        &DMA_DEVICE,
        &WDT_DEVICE,
        &CAN_DEVICE,
        &PWM_DEVICE,
    ] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
