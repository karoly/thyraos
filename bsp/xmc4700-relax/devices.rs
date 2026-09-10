// What the XMC4700 Relax Kit adds to the chip's `/dev`: the microSD
// slot, the on-board QSPI NOR, the PWM on LED1 and the ERU self-test
// on a pin this board leaves free. Compiled into the board crate as
// `board::devices`; the chip image registers its own devices, then
// calls `register`.

use thyra_drivers::sd::{CardError, SdCard};
use thyra_drivers::spinor::{self, BlockNor, SpiNor};
use thyra_drivers::xmc4::usic_spi::UsicSpi;
use thyra_drivers::xmc4::{gpio, sdmmc};
use thyra_hal::{NoDevice, OutputPin};
use thyra_kernel::dev::{self, Block, LazyBlock};
use thyra_kernel::kprintln;
use thyra_kernel::machine;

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
    info: if board::SDMMC_READ_ONLY { "microSD, 1-bit, read-only by policy" } else { "microSD, 1-bit, 24 MHz" },
    node: Some(board::SDMMC_PATH),
    block: Some(&SD),
    flash: None,
    reserved: 0,
    status: Some(sd_status),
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
    info: "N25Q032A NOR on USIC2_CH1",
    node: Some(board::QSPI_PATH),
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
    info: "CCU80 slice 2 on LED1; `pwm`",
    node: Some(board::CCU80_PATH),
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

    // The measured clock, or the 144 MHz the chip image configures
    // when the calibration task has not finished yet (it reads 0 for a
    // couple of seconds into the boot, and a zero clock makes every
    // period come out zero).
    let module_hz = match thyra_kernel::measure_cpu_hz() {
        0 => 144_000_000,
        h => h,
    };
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

/// What this board answers "which board are you?" with.
///
/// The XMC4700 publishes a chip id that names the part and its step,
/// not the individual die, so there is no serial to read out of the
/// microcontroller. The NOR next to it may have one: the JEDEC serial
/// command is answered by some makers' parts and ignored by others,
/// and the fitted Micron is in the second group as often as not. So
/// this asks, and if the chip has nothing to say, falls back to a
/// constant that is this board model's rather than this board's.
///
/// The difference matters when two Relax Kits share a segment: on the
/// constant they collide, and `cat /dev/eth0` is where that shows up,
/// because it prints which of the two answers it got.
const MODEL_ID: &[u8] = b"xmc4700-relax";

fn machine_id(out: &mut [u8; 16]) -> Option<(usize, machine::Source)> {
    if let Ok(Some(id)) = FLASH.with(|f| Ok(f.nor().unique_id())) {
        out[..8].copy_from_slice(&id);
        return Some((8, machine::Source::Board));
    }
    out[..MODEL_ID.len()].copy_from_slice(MODEL_ID);
    Some((MODEL_ID.len(), machine::Source::Model))
}

pub fn register() {
    machine::set_id_source(machine_id);
    for d in [&SD_DEVICE, &QFLASH_DEVICE, &PWM_DEVICE] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
