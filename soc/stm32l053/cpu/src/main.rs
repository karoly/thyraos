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
/// 27.47 kHz step. Channels 0 to 63 therefore run 433.05 to
/// 434.78 MHz.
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

// ---------------------------------------------------------------- //
// The HomeLink side: a remote for the car to learn, and an ear for it
// coming back.
//
// The car's HomeLink is a learn-and-replay remote: it watches a real
// transmitter, keeps what it saw, and sends it again on a button. It is
// 433 MHz only and the house's own door is 868, so the two can never
// meet. This board stands between them, and because it is the thing the
// car learns FROM, the code on the air is ours to invent: nothing here
// has to match any existing remote.
//
// The waveform is the one nearly every fixed-code 433 MHz remote sends,
// a PT2262-style tri-state frame, because that is the shape a universal
// receiver is built to recognise.
// ---------------------------------------------------------------- //

// This board has exactly one user LED, so it carries both indications
// and the button tells them apart: solid while B1 is held is the
// transmitter, and a second of light with B1 untouched is the receiver
// hearing our code. The daughter board brings no LED of its own, and
// LD2 is only usable at all because the shield's 0R links put SCK on D3
// and leave D13 alone.

/// Where the remote transmits: 433.92 MHz, which is where fixed-code
/// remotes in this band live.
const HL_TX_HZ: u32 = 433_920_000;

/// The alphas a held button walks through, as bit rates.
///
/// Nothing states which timing the car's receiver expects, and a
/// fixed-code remote in this band may use any of these: 200 us through
/// 500 us are all ordinary. Guessing one costs a trip to the car per
/// guess, so a press sends them all in turn instead and the right one
/// goes out within a few seconds whichever it is.
///
/// Every rate here is exact at the jitter-free divisor: 25 MHz / (8 *
/// bps) lands on a whole mantissa for each.
const HL_RATES: [u32; 6] = [5_000, 4_000, 3_125, 2_500, 2_000, 1_562];

/// The base pulse, PT2262's alpha, as a bit rate: 400 us.
///
/// At the jitter-free rate this is exact, `25 MHz / (8 * 2500)` giving
/// a mantissa of 1250 with nothing rounded away, so one bit on the air
/// is one alpha and the whole frame is a bit pattern.
const HL_BPS: u32 = 2_500;

/// Transmit power level, which `PA_MAXDBM` overrides upward anyway.
///
/// Kept low would be right for a bench, and wrong here: a learning
/// receiver has to be convinced, the carrier is only on while a button
/// is held, and the duty cycle that follows is far inside what the
/// 433 MHz ISM band allows.
const HL_TX_LEVEL: u8 = 0x1D;

/// The code this remote sends: twelve PT2262 positions, most
/// significant first. Change it and the car has to learn it again.
const HL_CODE: u16 = 0b1010_0110_1100;

/// One frame is twelve symbols of eight alphas plus a sync of
/// thirty-two, so 128 bits, so 16 bytes.
const HL_FRAME_BYTES: usize = 16;

/// How many frames one press sends. A learning receiver wants to see
/// the same thing several times before it believes it; eight frames is
/// 410 ms and fills the 128-byte FIFO exactly once.
const HL_FRAMES: usize = 8;

/// A PT2262 one: three alphas high, one low, sent twice.
const HL_SYM_ONE: u8 = 0b1110_1110;
/// A PT2262 zero: one alpha high, three low, sent twice.
const HL_SYM_ZERO: u8 = 0b1000_1000;

/// Build one frame into `out`.
///
/// A symbol is eight alphas and an alpha is one bit here, so a symbol
/// is exactly one byte and the frame is twelve of them followed by the
/// sync: one alpha high and thirty-one low, which is the long silence a
/// receiver locks onto.
fn hl_frame(code: u16, out: &mut [u8; HL_FRAME_BYTES]) {
    *out = [0u8; HL_FRAME_BYTES];
    for (i, b) in out.iter_mut().take(12).enumerate() {
        *b = if code >> (11 - i) & 1 == 1 { HL_SYM_ONE } else { HL_SYM_ZERO };
    }
    out[12] = 0x80;
}

/// Tune the radio to send that frame: amplitude modulation at the
/// jitter-free rate, straight out of the FIFO.
fn hl_tx_setup(radio: &mut Radio) -> Option<()> {
    radio.command(thyra_drivers::s2lp::CMD_SABORT);
    radio.set_base_frequency(HL_TX_HZ, XTAL_HZ, SCAN_CP_ISEL)?;
    radio.set_channel(0);
    radio.set_ook(XTAL_HZ, HL_BPS);
    radio.set_tx_power(HL_TX_LEVEL);
    radio.set_tx_direct_fifo();
    Some(())
}

/// Send the code once, as `HL_FRAMES` back-to-back frames.
///
/// The FIFO holds 128 bytes and the burst is exactly that, so it goes
/// in one write and the part clocks it out on its own timebase. The
/// wait is for the FIFO to drain rather than for a fixed delay: the
/// radio knows when it is done and the scheduler does not.
fn hl_transmit(radio: &mut Radio) -> bool {
    use thyra_drivers::s2lp as s2;

    let mut frame = [0u8; HL_FRAME_BYTES];
    hl_frame(HL_CODE, &mut frame);

    radio.command(s2::CMD_SABORT);
    radio.command(s2::CMD_FLUSHTXFIFO);
    for _ in 0..HL_FRAMES {
        radio.write_fifo(&frame);
    }
    radio.command(s2::CMD_TX);

    // Wait on the FIFO, not on the state. Direct mode has no packet
    // handler and so no idea the data ended: the part keys the carrier
    // until it is told to stop, and never leaves TX by itself.
    //
    // 8 frames of 128 alphas at 400 us is 410 ms; allow half again
    // before calling it stuck, counted in ticks because that is the
    // clock this task has.
    for _ in 0..(TICK_HZ * 3 / 4) {
        thyra_kernel::sched::sleep(1);
        if radio.tx_fifo_count() == 0 {
            // The last byte handed over is still going out: one byte is
            // eight alphas, so give it that before cutting the carrier.
            thyra_kernel::sched::sleep(1);
            radio.command(s2::CMD_SABORT);
            return true;
        }
    }
    radio.command(s2::CMD_SABORT);
    false
}

/// How long a gap of silence means "a frame is about to start".
///
/// The sync is thirty-one alphas low. Inside a frame the longest run of
/// zeros is three, so anything near twenty is unambiguous and leaves
/// room for a receiver that clips the gap short.
const HL_SYNC_MIN: u32 = 20;

/// Picks frames out of the bit stream the demodulator hands back.
///
/// Hunts for the sync gap, then reads twelve symbols. The first bit
/// after the gap is always high, because both symbols start high, so
/// that edge is the frame boundary and no separate alignment is needed.
#[derive(Default)]
struct HlRx {
    zeros: u32,
    armed: bool,
    bits: u32,
    acc: u8,
    sym: u32,
    code: u16,
}

impl HlRx {
    fn restart(&mut self) {
        self.armed = false;
        self.zeros = 0;
        self.bits = 0;
        self.acc = 0;
        self.sym = 0;
        self.code = 0;
    }

    /// Feed one bit; `Some` when twelve good symbols have closed a frame.
    fn push(&mut self, one: bool) -> Option<u16> {
        if !self.armed {
            if !one {
                self.zeros = self.zeros.saturating_add(1);
                return None;
            }
            if self.zeros < HL_SYNC_MIN {
                self.zeros = 0;
                return None;
            }
            // A high bit after a long enough gap is the first alpha of
            // the first symbol.
            self.restart();
            self.armed = true;
        }
        self.acc = self.acc << 1 | one as u8;
        self.bits += 1;
        if self.bits < 8 {
            return None;
        }
        self.bits = 0;
        let sym = core::mem::take(&mut self.acc);
        let one = match sym {
            HL_SYM_ONE => true,
            HL_SYM_ZERO => false,
            // Anything else is noise or a clipped edge: give up on this
            // frame rather than report half of it.
            _ => {
                self.restart();
                return None;
            }
        };
        self.code = self.code << 1 | one as u16;
        self.sym += 1;
        if self.sym < 12 {
            return None;
        }
        let code = self.code;
        self.restart();
        Some(code)
    }
}

/// Run the decoder over the encoder's own output.
///
/// The two halves have to agree about a frame before either is worth
/// trusting on the air, and nothing about that needs a radio. Two
/// frames rather than one, because the sync a frame ends with is the
/// gap the next frame's decode begins from.
fn hl_selftest() -> bool {
    let mut frame = [0u8; HL_FRAME_BYTES];
    hl_frame(HL_CODE, &mut frame);
    let mut rx = HlRx::default();
    let mut got = None;
    for _ in 0..2 {
        for &byte in &frame {
            for i in (0..8).rev() {
                if let Some(c) = rx.push(byte >> i & 1 == 1) {
                    got = Some(c);
                }
            }
        }
    }
    got == Some(HL_CODE)
}

/// Listen on the same frequency and rate the remote sends at.
fn hl_rx_setup(radio: &mut Radio) -> Option<()> {
    use thyra_drivers::s2lp as s2;
    radio.command(s2::CMD_SABORT);
    radio.set_base_frequency(HL_TX_HZ, XTAL_HZ, SCAN_CP_ISEL)?;
    radio.set_channel(0);
    radio.set_ook(XTAL_HZ, HL_BPS);
    radio.set_channel_filter(SCAN_CHFLT_M, SCAN_CHFLT_E);
    radio.set_rx_direct_fifo();
    radio.command(s2::CMD_FLUSHRXFIFO);
    radio.command(s2::CMD_RX);
    Some(())
}

/// Drain whatever has arrived and hand back a frame if one closed.
///
/// At 2500 bps the FIFO gains about three bytes a tick and holds 128,
/// so polling every tick is four hundred times faster than it needs to
/// be; the bound below is what a burst can deliver, not a deadline.
fn hl_rx_poll(radio: &mut Radio, rx: &mut HlRx) -> Option<u16> {
    let n = radio.rx_fifo_count() as usize;
    if n == 0 {
        return None;
    }
    let mut buf = [0u8; 32];
    let n = n.min(buf.len());
    radio.read_fifo(&mut buf[..n]);
    let mut seen = None;
    for &byte in &buf[..n] {
        for i in (0..8).rev() {
            if let Some(c) = rx.push(byte >> i & 1 == 1) {
                seen = Some(c);
            }
        }
    }
    seen
}

/// B1 went down: tune for transmit and say so once.
fn hl_press_start(radio: &mut Radio) {
    if hl_tx_setup(radio).is_none() {
        thyra_kernel::kprintln!("homelink: {HL_TX_HZ} Hz is outside the part's bands");
        return;
    }
    thyra_kernel::kprintln!(
        "homelink: sending {:#05x} at {}.{:03} MHz while B1 is held, cycling {} timings",
        HL_CODE,
        HL_TX_HZ / 1_000_000,
        HL_TX_HZ % 1_000_000 / 1000,
        HL_RATES.len()
    );
}

/// B1 came up: stop, and report roughly how long the carrier was on.
fn hl_press_end(radio: &mut Radio) {
    radio.command(thyra_drivers::s2lp::CMD_SABORT);
    thyra_kernel::kprintln!("homelink: B1 released, listening again");
}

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
static APP: thyra_kernel::task::Task<2304> = thyra_kernel::task::Task::new();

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

fn homelink() {
    let mut radio = radio_up();

    // One sweep at boot, as a picture of what the band looks like
    // before anything here transmits into it.
    if let Some(r) = radio.as_mut() {
        if let Some(step) = scan_setup(r) {
            scan_sweep(r, step);
        }
    }

    let mut led = board::take_led(0);
    let mut button = board::take_button(0);
    let mut rx = HlRx::default();

    if !hl_selftest() {
        thyra_kernel::kprintln!("homelink: SELFTEST FAILED, encoder and decoder disagree");
    }
    let listening = radio.as_mut().and_then(hl_rx_setup).is_some();
    thyra_kernel::kprintln!(
        "homelink: code {HL_CODE:#05x} at {}.{:03} MHz; B1 sends it, {}",
        HL_TX_HZ / 1_000_000,
        HL_TX_HZ % 1_000_000 / 1000,
        if listening { "listening for it" } else { "NOT listening" }
    );

    let mut was_pressed = false;
    let mut rate_ix = 0usize;
    // Ticks the match light still has to run. A countdown rather than a
    // deadline, so it cannot be left on by a wrap.
    let mut lit: u32 = 0;
    let mut ticks: u32 = 0;
    loop {
        thyra_kernel::sched::sleep(1);
        ticks = ticks.wrapping_add(1);

        // B1 held down keeps sending, because that is what a remote
        // does and what a learning receiver expects to watch: HomeLink
        // wants to see the same frames for a few seconds, not once.
        // Transmitting retunes the part, so listening is re-armed on
        // release.
        let pressed = button.as_ref().is_some_and(|b| b.is_pressed());
        if let Some(r) = radio.as_mut() {
            if pressed {
                if !was_pressed {
                    rate_ix = 0;
                    hl_press_start(r);
                    // Solid for as long as the carrier is on. At the
                    // car the console is not visible and this is the
                    // only confirmation the press was taken.
                    if let Some(l) = led.as_mut() {
                        l.on();
                    }
                    // Drop any match light still running, so its
                    // countdown cannot darken the transmit one.
                    lit = 0;
                }
                r.set_ook(XTAL_HZ, HL_RATES[rate_ix]);
                hl_transmit(r);
                rate_ix = (rate_ix + 1) % HL_RATES.len();
            } else if was_pressed {
                hl_press_end(r);
                if let Some(l) = led.as_mut() {
                    l.off();
                }
                rx.restart();
                hl_rx_setup(r);
            }
        }
        was_pressed = pressed;

        if listening {
            if let Some(code) = radio.as_mut().and_then(|r| hl_rx_poll(r, &mut rx)) {
                if code == HL_CODE {
                    thyra_kernel::kprintln!("homelink: heard our code {code:#05x}");
                    if let Some(l) = led.as_mut() {
                        l.on();
                    }
                    // Hold it long enough to be seen, and re-arm on
                    // every frame while the car is still repeating.
                    lit = TICK_HZ;
                } else {
                    thyra_kernel::kprintln!("homelink: heard {code:#05x}, not ours");
                }
            }
        }

        if lit > 0 {
            lit -= 1;
            if lit == 0 {
                if let Some(l) = led.as_mut() {
                    l.off();
                }
            }
        }

        // The console carries liveness here, because the LED is the
        // match indicator and must not also blink.
        if ticks % (TICK_HZ * 60) == 0 {
            let stack = thyra_kernel::sched::stack_usage(thyra_kernel::sched::current());
            let (used, total) = stack.unwrap_or((0, 0));
            thyra_kernel::kprintln!(
                "up {} s, app stack {used}/{total} bytes",
                thyra_kernel::timer::ticks() / TICK_HZ
            );
        }
    }
}

fn spawn_app(_core: thyra_kernel::task::CoreId, _cluster: thyra_kernel::task::ClusterId) {
    if APP.spawn("homelink", 2, homelink).is_err() {
        thyra_kernel::kprintln!("homelink: no thread slot");
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_armv6m::park()
}
