// What the LPCXpresso55S69 adds to the chip's `/dev`: the parts NXP
// soldered on and the headers it exposes. Compiled into the board
// crate as `board::devices`; the chip image registers its own
// devices, then calls `register`.

use thyra_drivers::lpc55::{ctimer, gpio, i2c, iocon, pint, sdif, spi, syscon};
use thyra_drivers::sd::{CardError, SdCard};
use thyra_drivers::spinor::{self, BlockNor, SpiNor};
use thyra_hal::{BlockDevice, I2cBus, NoDevice, OutputPin, SpiBus};
use thyra_kernel::dev;
use thyra_kernel::dev::LazyBlock;
use thyra_kernel::kprintln;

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
    node: None,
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
    // The core clock as the selectors say it (the image measured it
    // at boot; here the decode is enough for a 20 kHz carrier).
    let hz = syscon::ClockTree::read(board::XTAL_HZ).cpu_hz().unwrap_or(board::CPU_HZ);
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
    node: Some(board::ACCEL_I2C_PATH),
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
    node: Some(board::ACCEL_I2C_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(accel_status),
};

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
    node: Some(board::HS_SPI_PATH),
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
    node: Some(board::HS_SPI_PATH),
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
    node: Some(board::SD_PATH),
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

pub fn register() {
    for d in [&PWM_DEVICE, &I2C_DEVICE, &ACCEL_DEVICE, &SPI_DEVICE, &SD_DEVICE, &FLASH_DEVICE] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
