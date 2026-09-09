//! What this board puts in `/dev`.
//!
//! Every driver the board grows registers here so `ls /dev` has one
//! source and `cat /dev/<name>` reads it (ADR 0003).

use board_current as board;
use thyra_drivers::mcxn::{adc, crc, ctimer, dma, flexspi, freqme, gpio, gpioirq, i3c, port, rtc, syscon, wwdt};
use thyra_hal::NoDevice;
use thyra_kernel::dev;
use thyra_kernel::dev::LazyBlock;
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
    info: "microsecond timebase on CTIMER1 from FRO12M, 32-bit and wrapping",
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

// ---- PWM on the red LED ------------------------------------------------------------

/// `cat /dev/pwm0`: the period and duty as CTIMER0 has them, and the
/// pad sampled for a tenth of a second to say what actually comes out.
fn pwm_status() {
    let (timer, channel) = (board::PWM_LED_CTIMER as usize, board::PWM_LED_MATCH as usize);
    let (period, on, counting) = ctimer::pwm_state(timer, channel);
    if !counting {
        return kprintln!("  not running (`pwm <percent>` starts it on {})", board::LED_NAMES[0]);
    }
    kprintln!(
        "  CTIMER{timer} match {channel}: {on} of {period} counts on ({} %), {} Hz from FRO_HF",
        on * 100 / period.max(1),
        syscon::FRO_HF_48M_HZ / period.max(1)
    );
    let pin = gpio::Pin::from_ref(board::LED_NODES[0].pin);
    let (mut low, mut edges, mut samples) = (0u32, 0u32, 0u32);
    let mut last = pin.level();
    let start = thyra_kernel::timer::ticks();
    while thyra_kernel::timer::ticks().wrapping_sub(start) < 10 {
        let now = pin.level();
        if now != last {
            edges += 1;
            last = now;
        }
        if !now {
            low += 1;
        }
        samples += 1;
    }
    if samples > 0 {
        kprintln!("  pad measures {} % lit (low) at about {} Hz", low * 100 / samples, edges * 10 / 2);
    }
}

static PWM_DEVICE: dev::Device = dev::Device {
    name: "pwm0",
    class: dev::Class::Other("pwm"),
    info: "CTIMER0 match 0 on P0.10 (the red LED); `pwm <percent>` sets the brightness",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(pwm_status),
};

thyra_cmd::command!("pwm", "pwm <0-100>: light the red LED from CTIMER0 at 20 kHz", |args| {
    let Ok(percent) = args.trim().parse::<u32>() else {
        return kprintln!("usage: pwm <0-100>   (state: cat /dev/pwm0)");
    };
    if percent > 100 {
        return kprintln!("usage: pwm <0-100>");
    }
    let (timer, channel) = (board::PWM_LED_CTIMER as usize, board::PWM_LED_MATCH as usize);
    let period = ctimer::pwm_up(timer, channel, 20_000);
    if period == 0 {
        return kprintln!("pwm: cannot make 20 kHz from FRO_HF");
    }
    ctimer::pwm_duty(timer, channel, period * percent / 100);
    let pin = board::LED_NODES[0].pin;
    port::function(pin.port, pin.pin, board::PWM_LED_AF as u8);
    kprintln!("pwm: {} lit {percent} % from CTIMER{timer} match {channel}, {period} counts at 20 kHz", board::LED_NAMES[0]);
});

// `edgetest`: the port interrupt proven without a finger on a button.
// The red LED's pad carries the PWM's carrier; an interrupt slot on
// that pad counts its edges for a second, which should be the carrier
// frequency, give or take the rate an interrupt per edge can be
// taken at.
thyra_cmd::command!("edgetest", "edgetest: count the PWM pad's edges through the port interrupt for a second", |_| {
    let (timer, channel) = (board::PWM_LED_CTIMER as usize, board::PWM_LED_MATCH as usize);
    let period = ctimer::pwm_up(timer, channel, 500);
    if period == 0 {
        return kprintln!("edgetest: no PWM");
    }
    ctimer::pwm_duty(timer, channel, period / 2);
    let pin = board::LED_NODES[0].pin;
    port::function(pin.port, pin.pin, board::PWM_LED_AF as u8);
    let Some(slot) = gpioirq::claim() else {
        return kprintln!("edgetest: no interrupt slot left");
    };
    gpioirq::attach(slot, pin.port, pin.pin, gpioirq::Edge::Rising);
    let before = gpioirq::edges(slot);
    thyra_kernel::sched::sleep_ms(1000);
    let seen = gpioirq::edges(slot) - before;
    kprintln!("edgetest: {seen} rising edges in 1 s on {} through GPIO{} interrupt 0 (expected about 500)", board::LED_NAMES[0], pin.port);
    gpioirq::wait(slot);
    kprintln!("edgetest: and a wait on the slot returned on the next edge");
});

// ---- the sensor bus and the temperature sensor on it ----------------------

/// I3C1 as the sensor bus, in I2C mode, 400 kHz from FRO_HF over two.
fn sensor_bus() -> i3c::I3c {
    let index = (board::TEMP_I3C.base - 0x4002_1000) / 0x1000;
    port::function_pull(board::TEMP_SCL.port, board::TEMP_SCL.pin, board::TEMP_SCL.af, port::Pull::Up);
    port::function_pull(board::TEMP_SDA.port, board::TEMP_SDA.pin, board::TEMP_SDA.af, port::Pull::Up);
    port::function(board::TEMP_PUR.port, board::TEMP_PUR.pin, board::TEMP_PUR.af);
    i3c::I3c::new(index, 2, 400_000)
}

/// The P3T1755's I2C address on this board and its temperature
/// register: 12 bits left-aligned in two bytes, 0.0625 C per count,
/// two's complement (NXP's `fsl_p3t1755.c`).
const P3T1755_ADDR: u8 = 0x48;
const P3T1755_TEMP: u8 = 0x00;

fn temp_status() {
    let bus = sensor_bus();
    let mut raw = [0u8; 2];
    match bus.i2c_write_read(P3T1755_ADDR, &[P3T1755_TEMP], &mut raw) {
        Ok(()) => {
            let counts = ((((raw[0] as u16) << 8) | raw[1] as u16) as i16) >> 4;
            let milli = counts as i32 * 625 / 10;
            kprintln!(
                "  P3T1755 at 0x{P3T1755_ADDR:02x}: {}.{:03} C (raw {:#04x} {:#04x})",
                milli / 1000,
                (milli % 1000).unsigned_abs(),
                raw[0],
                raw[1]
            );
        }
        Err(e) => kprintln!("  P3T1755 at 0x{P3T1755_ADDR:02x}: no reading ({e:?})"),
    }
}

static TEMP_DEVICE: dev::Device = dev::Device {
    name: "temp",
    class: dev::Class::Other("sensor"),
    info: "P3T1755 temperature sensor on I3C1 (I2C mode, P1.17/P1.16)",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(temp_status),
};

thyra_cmd::command!("i3cscan", "i3cscan: probe every I2C address on the sensor bus", |_| {
    let bus = sensor_bus();
    let mut found = 0;
    for addr in 0x08u8..0x78 {
        if bus.i2c_probe(addr) {
            kprintln!("  0x{addr:02x} answers");
            found += 1;
        }
    }
    kprintln!("i3cscan: {found} device(s) on I3C1 in I2C mode");
});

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
    info: "CRC engine; `cat` checks CRC-32 and CRC-32/MPEG-2 against known vectors",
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
    info: "16-bit ADC against VREFH; `adc <channel>` reads ADC0_n, `cat` the die temperature",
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
    info: "eDMA, 16 channels; memory to memory proven by `dmatest`",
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

// ---- the QSPI flash --------------------------------------------------------

/// Route the seven pins (no pull, the input buffer on, as NXP's pin
/// table has them) and bring the controller up, once.
fn qspi_up() -> Result<(), flexspi::Error> {
    static UP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    if UP.load(core::sync::atomic::Ordering::Acquire) {
        return Ok(());
    }
    for p in [board::QSPI_SS0, board::QSPI_SCLK, board::QSPI_DQS, board::QSPI_D0, board::QSPI_D1, board::QSPI_D2, board::QSPI_D3] {
        port::function(p.port, p.pin, p.af);
    }
    flexspi::init()?;
    UP.store(true, core::sync::atomic::Ordering::Release);
    Ok(())
}

fn qspi_status() {
    if let Err(e) = qspi_up() {
        return kprintln!("  controller did not come up ({e:?})");
    }
    match flexspi::jedec_id() {
        Ok(id) => kprintln!(
            "  JEDEC id {:02x} {:02x} {:02x} ({})",
            id[0],
            id[1],
            id[2],
            if id == [0xEF, 0x40, 0x17] { "Winbond W25Q64, as fitted" } else { "not the W25Q64 expected" }
        ),
        Err(e) => kprintln!("  no JEDEC id ({e:?})"),
    }
    match (flexspi::status(), flexspi::status2()) {
        (Ok(s1), Ok(s2)) => kprintln!(
            "  status {s1:#04x} {s2:#04x}: {}busy, quad {}",
            if s1 & 1 != 0 { "" } else { "not " },
            if s2 & 2 != 0 { "enabled" } else { "NOT enabled (quad reads will fail)" }
        ),
        (a, b) => kprintln!("  status unreadable ({a:?}, {b:?})"),
    }
}

static QSPI_SCRATCH: flexspi::Scratch = flexspi::Scratch::new();

/// The chip as a device: the controller up and the fitted part
/// answering its JEDEC id, or nothing.
fn flash_up() -> Result<flexspi::QspiNor, NoDevice> {
    qspi_up().map_err(|_| NoDevice)?;
    match flexspi::jedec_id() {
        Ok([0xEF, 0x40, 0x17]) => Ok(flexspi::QspiNor::new(&QSPI_SCRATCH)),
        _ => Err(NoDevice),
    }
}

static FLASH: LazyBlock<flexspi::QspiNor, NoDevice> = LazyBlock::new(flash_up);

static QSPI_DEVICE: dev::Device = dev::Device {
    name: "flash0",
    class: dev::Class::Block,
    info: "W25Q64 8 MiB QSPI flash on FlexSPI0, 512-byte blocks and 4 KiB erase sectors; `qspitest` exercises the last sector",
    block: Some(&FLASH),
    flash: Some(&FLASH),
    reserved: 0,
    status: Some(qspi_status),
};

static mut QSPI_BUF: [u8; 256] = [0; 256];

thyra_cmd::command!("qspitest", "qspitest: erase, program and read back the flash's last sector", |_| {
    if let Err(e) = qspi_up() {
        return kprintln!("qspitest: controller did not come up ({e:?})");
    }
    let sector = (flexspi::FLASH_KIB as u32 * 1024) - flexspi::SECTOR as u32;
    // SAFETY: the one caller of this buffer, the shell thread.
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(QSPI_BUF) };
    let t0 = ctimer::micros();
    if let Err(e) = flexspi::erase_sector(sector) {
        return kprintln!("qspitest: erase failed ({e:?})");
    }
    let t_erase = ctimer::micros().wrapping_sub(t0);
    if let Err(e) = flexspi::read_single(sector, buf) {
        return kprintln!("qspitest: read after erase failed ({e:?})");
    }
    if let Some(i) = buf.iter().position(|&b| b != 0xFF) {
        return kprintln!("qspitest: byte {i} is {:#04x} after the erase, not 0xff: FAIL", buf[i]);
    }
    let mut pattern = [0u8; 256];
    for (i, b) in pattern.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(7).wrapping_add(0x5A);
    }
    let t1 = ctimer::micros();
    if let Err(e) = flexspi::program_page(sector, &pattern) {
        return kprintln!("qspitest: program failed ({e:?})");
    }
    let t_prog = ctimer::micros().wrapping_sub(t1);
    buf.fill(0);
    if let Err(e) = flexspi::read_single(sector, buf) {
        return kprintln!("qspitest: single-line read failed ({e:?})");
    }
    if let Some(i) = buf.iter().zip(pattern.iter()).position(|(a, b)| a != b) {
        return kprintln!("qspitest: single-line read: byte {i} is {:#04x}, wanted {:#04x}: FAIL", buf[i], pattern[i]);
    }
    buf.fill(0);
    let t2 = ctimer::micros();
    if let Err(e) = flexspi::read_quad(sector, buf) {
        return kprintln!("qspitest: quad read failed ({e:?})");
    }
    let t_read = ctimer::micros().wrapping_sub(t2);
    match buf.iter().zip(pattern.iter()).position(|(a, b)| a != b) {
        Some(i) => kprintln!("qspitest: quad read: byte {i} is {:#04x}, wanted {:#04x}: FAIL", buf[i], pattern[i]),
        None => kprintln!(
            "qspitest: sector {sector:#x} erased in {t_erase} us, a page programmed in {t_prog} us, read back on one line and on four ({t_read} us): PASS"
        ),
    }
});

pub fn register() {
    // Latch why the part came up before anything else can reset it.
    let _ = wwdt::last_reset();
    if rtc::init() {
        kprintln!("rtc: calendar kept across the reset");
    }
    for d in [&CONSOLE_DEVICE, &CLK_DEVICE, &TIMER_DEVICE, &WDT_DEVICE, &RTC_DEVICE, &PWM_DEVICE, &TEMP_DEVICE, &CRC_DEVICE, &ADC_DEVICE, &DMA_DEVICE, &QSPI_DEVICE] {
        if !dev::register(d) {
            kprintln!("dev: no slot for {}", d.name);
        }
    }
}
