//! ThyraOS on the STM32L053R8, the Cortex-M0+ on a NUCLEO-L053R8 with
//! the STEVAL-FKI433V2 radio board on its headers.
//!
//! This is the smallest machine in the tree by a wide margin: 8 KiB of
//! RAM and 64 KiB of flash, against a board like the MCXN947's 1 MiB
//! and 176 KiB. Two consequences run through the whole image.
//!
//! **The kernel is built `tiny`.** Its static floor (thread table,
//! timer service stack, console buffer) is 8.4 kB at the usual sizes,
//! which does not fit in 8 KiB at all, never mind leaving room for a
//! task. The feature scales those four statics; nothing else changes.
//!
//! **There is no shell and no example.** The interactive shell wants
//! about 40 kB of RAM, most of it one task stack. What this image runs
//! is one task, which is what a radio node is: the console is here to
//! report, not to be typed at.
//!
//! Run: `cargo xtask run l053`

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::stm32_usart::Stm32Usart;
use thyra_drivers::stm32l0::{clocks, gpio, rcc};
use thyra_hal::OutputPin;
use thyra_kernel::BootInfo;

static UART: Stm32Usart = unsafe { Stm32Usart::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    UART.write_byte(b);
}

fn irq_init() {
    thyra_arch_armv6m::init_irqs_and_timer(clocks::CORE_HZ);
}

/// The core clock, which this image sets and therefore knows. The part
/// has no cycle counter to measure it with, so the honest answer is the
/// one the clock tree was left at.
fn measure_cpu_hz() -> u32 {
    clocks::CORE_HZ
}

/// Route the console pins to USART2 and turn the peripheral on.
///
/// The pins carry their alternate function in the tree
/// (`PA2.4`/`PA3.4`), so nothing here names a number the board did not
/// state.
fn console_up(hz: u32) {
    rcc::enable(rcc::APB1ENR, rcc::USART2EN);
    gpio::Pin::from_ref(board::CONSOLE_TX).into_alternate(board::CONSOLE_TX.af);
    gpio::Pin::from_ref(board::CONSOLE_RX).into_alternate(board::CONSOLE_RX.af);
    // No FIFO on this part: CR1 bit 29 is reserved here and FIFOEN on
    // the H7 the driver was written for.
    UART.init_without_fifo(hz, 115200);
}

#[no_mangle]
extern "C" fn kmain() -> ! {
    // Before anything else: the vector table is at the base of flash,
    // where this image is linked.
    thyra_arch_armv6m::init_cpu(0x0800_0000);
    let hz = clocks::init();
    console_up(hz);
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::kprintln!(
        "clocks: cpu {} MHz (HSI16, no PLL), console USART2 at 115200",
        hz / 1_000_000
    );
    thyra_kernel::main(&BootInfo {
        arch: "armv6m",
        platform: board::BOARD,
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv6m::sync_code,
        idle: thyra_arch_armv6m::wait_for_interrupt,
        park: thyra_arch_armv6m::park,
        reboot: thyra_arch_armv6m::reboot,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: 0,
        irq_register: thyra_arch_armv6m::irq_register,
        ipc_notify: None,
        app_tasks: spawn_app,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv6m::SCHED_API,
    })
}

/// Drain the receive register into the kernel's stdin. Runs in
/// interrupt context, so it does the least work that empties the
/// hardware.
fn uart_rx_isr() {
    while let Some(b) = UART.read_byte() {
        thyra_kernel::console::stdin_push(b);
    }
}

fn platform_tasks() {
    board::register_devices();
    if let Some(irq) = board::CONSOLE.mmio.irq {
        UART.enable_rx_interrupt();
        thyra_kernel::irq::register(irq as usize, uart_rx_isr);
    }
}

/// The radio as this board wires it: ST's part, over this part's older
/// SPI block, with two of the motherboard's pins.
type Radio = thyra_drivers::s2lp::S2lp<
    thyra_drivers::stm32l0::spi::Spi,
    gpio::Output,
    gpio::Output,
>;

/// Bring the radio up and ask it who it is.
///
/// This is the whole point of the board, and the first thing worth
/// asking: the part number comes back only if the bus, the chip select,
/// the clock polarity and the shutdown pin are all right, so one line
/// of output settles the wiring.
fn radio_up() -> Option<Radio> {
    use thyra_drivers::s2lp::{S2lp, PARTNUM, VERSION};
    use thyra_drivers::stm32l0::spi::{Div, Mode, Spi};

    rcc::enable(rcc::APB2ENR, rcc::SPI1EN);
    gpio::Pin::from_ref(board::RADIO_MOSI).into_alternate(board::RADIO_MOSI.af);
    gpio::Pin::from_ref(board::RADIO_MISO).into_alternate(board::RADIO_MISO.af);
    gpio::Pin::from_ref(board::RADIO_SCK).into_alternate(board::RADIO_SCK.af);
    // The EEPROM shares this bus. Hold it deselected rather than trust
    // its pull-up, which is the difference between "idle" and "cannot
    // answer".
    let mut eeprom_cs = gpio::Pin::from_ref(board::EEPROM_CS).into_output();
    eeprom_cs.set_high();

    // SAFETY: SPI1's clock is on and nothing else drives this block.
    let spi = unsafe { Spi::new(board::RADIO_SPI.base) };
    // 2 MHz, well inside the part's 10 MHz ceiling and gentle on a
    // stack of headers.
    spi.init(Mode::Mode0, Div::By8);

    let cs = gpio::Pin::from_ref(board::RADIO_CS).into_output();
    let sdn = gpio::Pin::from_ref(board::RADIO_SDN).into_output();
    let mut radio = S2lp::new(spi, cs, sdn);
    radio.power_up(thyra_kernel::sched::sleep);

    let (partnum, version) = radio.device_info();
    if (partnum, version) == (PARTNUM, VERSION) {
        thyra_kernel::kprintln!("radio: S2-LP present, part {partnum:#04x} version {version:#04x}");
        Some(radio)
    } else {
        thyra_kernel::kprintln!(
            "radio: no S2-LP (read part {partnum:#04x} version {version:#04x}, expected {PARTNUM:#04x}/{VERSION:#04x})"
        );
        None
    }
}

/// The crystal on the STEVAL daughter board.
///
/// Not printed on it and not in UM2149, which claims 8 MHz, a value
/// outside the two ranges the part accepts at all. Three things agree
/// on 50 MHz instead: the base configuration UM2149 exports decodes
/// through eq. (7) to exactly 868.000 MHz only at this value, and its
/// `BS` = 0 confines it to the 826-1055 MHz band, which rules out the
/// 24-26 MHz group; and `XO_RCO_CONF1` comes out of reset with
/// `PD_CLKDIV` clear, which section 4.7 says is the setting for a
/// 48-52 MHz crystal and the wrong one for a 24-26 MHz part.
const XTAL_HZ: u32 = 50_000_000;

/// Where the sweep starts: the bottom of the 433 MHz ISM band.
const SCAN_BASE_HZ: u32 = 433_050_000;

/// Channel spacing, in units of `fxo / 2^15` = 1525.88 Hz, giving a
/// 27.47 kHz step. Sixty-four of them span 1.76 MHz, which covers
/// 433.05 to 434.81 MHz.
const SCAN_CHSPACE: u8 = 18;

/// How many channels one sweep visits, and the width of the line it
/// prints.
const SCAN_CHANNELS: usize = 64;

/// The RX channel filter, Table 44 mantissa 0 exponent 5: 28.0 kHz at
/// a 26 MHz digital clock, so 26.9 kHz at this board's 25 MHz, which
/// is the channel step. A filter much wider than the step smears
/// neighbouring buckets into each other.
const SCAN_CHFLT_M: u8 = 0;
const SCAN_CHFLT_E: u8 = 5;

/// Charge pump current for a VCO at 8 x 433 MHz = 3464 MHz with a
/// 50 MHz crystal: Table 37's 3460 row. The reset value of `SYNT3`
/// carries the 3760 row's instead, so this has to be written.
const SCAN_CP_ISEL: u8 = 0b011;

/// The one application task, and the whole demonstration for now: the
/// board's LED says the scheduler is running, and the console says the
/// clock is.
///
/// Two and a quarter kilobytes of the eight, which is a lot to spend
/// and was measured rather than chosen. `core::fmt` is deep on this
/// architecture, and this part has no MPU: at 512 bytes the task
/// corrupted memory below its stack and wandered off mid-print, with
/// nothing to say so. The sweep's own line is the deepest thing here
/// and marks 1764 bytes, so 2048 left too little; the extra 256 comes
/// out of the boot and interrupt stack, which keeps well over the
/// kilobyte the linker asserts for an eight-word exception frame. The
/// periodic line reports the high-water mark, because on a board with
/// no stack guards and no `stacks` command that number is the only
/// warning anyone gets.
static BLINK: thyra_kernel::task::Task<2304> = thyra_kernel::task::Task::new();

/// The kernel's tick rate, for turning ticks into seconds.
const TICK_HZ: u32 = thyra_kernel::timer::TICK_HZ as u32;

/// Tune the radio for a sweep, once.
///
/// Returns the hertz per channel, so the caller can turn a channel
/// index back into a frequency without repeating the arithmetic.
fn scan_setup(radio: &mut Radio) -> Option<u32> {
    use thyra_drivers::s2lp;

    radio.set_channel_filter(SCAN_CHFLT_M, SCAN_CHFLT_E);
    radio.set_channel_space(SCAN_CHSPACE);
    radio.set_base_frequency(SCAN_BASE_HZ, XTAL_HZ, SCAN_CP_ISEL)?;
    Some(s2lp::channel_step(XTAL_HZ, SCAN_CHSPACE))
}

/// One channel's power, in dBm, or `None` if the part did not reach RX.
///
/// The dwell is one tick. The RSSI filter needs `24 * 2^CHFLT_E / fdig`
/// to settle, which is 31 us at this filter and clock; a tick is 10 ms,
/// so the wait is the scheduler's granularity rather than the radio's
/// requirement. Every bucket checks it actually got to RX, because a
/// channel that silently failed to lock would otherwise report the
/// noise floor and look like a quiet channel.
fn scan_channel(radio: &mut Radio, chnum: u8) -> Option<i16> {
    use thyra_drivers::s2lp;

    radio.command(s2lp::CMD_SABORT);
    radio.set_channel(chnum);
    radio.command(s2lp::CMD_RX);
    thyra_kernel::sched::sleep(1);
    if radio.state() != s2lp::STATE_RX {
        return None;
    }
    let dbm = radio.rssi_dbm();
    // A raw zero is the bottom of the register's scale, -146 dBm,
    // which is below thermal noise in any bandwidth and so is never a
    // reading: it means the filter has not produced a sample yet. The
    // first sweep after tuning sees it, because the first entry into
    // RX also runs the synthesizer's automatic VCO calibration.
    (dbm > -146).then_some(dbm)
}

/// The ramp a bucket's power is drawn with, quietest first.
const RAMP: &[u8; 8] = b" .:-=+*#";

/// Sweep the band once and print it as one line.
///
/// One line rather than sixty-four: `core::fmt` is the deepest thing
/// this task does and this part has no stack guard, so the sweep is
/// rendered into a buffer and formatted once.
fn scan_sweep(radio: &mut Radio, step_hz: u32) {
    let mut row = [b' '; SCAN_CHANNELS];
    let mut peak_dbm = i16::MIN;
    let mut peak_ch = 0usize;
    let mut floor_dbm = i16::MAX;
    let mut failed = 0u32;

    for ch in 0..SCAN_CHANNELS {
        let Some(dbm) = scan_channel(radio, ch as u8) else {
            row[ch] = b'?';
            failed += 1;
            continue;
        };
        if dbm > peak_dbm {
            peak_dbm = dbm;
            peak_ch = ch;
        }
        if dbm < floor_dbm {
            floor_dbm = dbm;
        }
        // -130 dBm and below is the bottom of the ramp, -60 and above
        // the top; the span between them is what a room shows.
        let clamped = dbm.clamp(-130, -60);
        row[ch] = RAMP[((clamped + 130) as usize * (RAMP.len() - 1)) / 70];
    }

    if failed == SCAN_CHANNELS as u32 {
        thyra_kernel::kprintln!("scan: no channel reached RX");
        return;
    }

    let peak_hz = SCAN_BASE_HZ + step_hz * peak_ch as u32;
    // Integers only: no float formatting on a part with no FPU and no
    // stack to spare.
    // SAFETY: every byte of `row` is written from `RAMP` or is b'?',
    // all of which are ASCII, so the buffer is valid UTF-8 by
    // construction. Validating it again costs more flash than this
    // part has to spare.
    let drawn = unsafe { core::str::from_utf8_unchecked(&row) };
    thyra_kernel::kprintln!(
        "scan [{drawn}] peak {}.{:03} MHz {} dBm, floor {} dBm",
        peak_hz / 1_000_000,
        peak_hz % 1_000_000 / 1000,
        peak_dbm,
        floor_dbm
    );
}

fn blink() {
    let mut radio = radio_up();
    let step = radio.as_mut().and_then(scan_setup);
    if let Some(step) = step {
        thyra_kernel::kprintln!(
            "scan: base {}.{:03} MHz, {} channels of {} Hz, filter 26.9 kHz",
            SCAN_BASE_HZ / 1_000_000,
            SCAN_BASE_HZ % 1_000_000 / 1000,
            SCAN_CHANNELS,
            step
        );
    }

    let mut led = board::take_led(0);
    let mut sweeps: u32 = 0;
    loop {
        // The LED marks a sweep rather than a half second now: there is
        // no RAM on this part for a second task, so the scan runs in
        // this one and owns its cadence.
        if let Some(l) = led.as_mut() {
            l.toggle();
        }
        match (radio.as_mut(), step) {
            (Some(r), Some(step)) => scan_sweep(r, step),
            // Nothing to scan: keep the old half-second blink so the
            // board still says the scheduler is alive.
            _ => thyra_kernel::sched::sleep(TICK_HZ / 2),
        }
        sweeps = sweeps.wrapping_add(1);
        // Once a minute's worth of sweeps, not every one: this console
        // is a report.
        if sweeps % 64 == 0 {
            let stack = thyra_kernel::sched::stack_usage(thyra_kernel::sched::current());
            let (used, total) = stack.unwrap_or((0, 0));
            thyra_kernel::kprintln!(
                "up {} s, blink stack {used}/{total} bytes",
                thyra_kernel::timer::ticks() / TICK_HZ
            );
        }
    }
}

fn spawn_app(_core: thyra_kernel::task::CoreId, _cluster: thyra_kernel::task::ClusterId) {
    if BLINK.spawn("blink", 2, blink).is_err() {
        thyra_kernel::kprintln!("blink: no thread slot");
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_armv6m::park()
}
