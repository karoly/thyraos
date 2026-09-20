//! Shell commands for a STEVAL-FKI433V2 on the ARDUINO headers:
//! `radio` and `scan`.
//!
//! The daughter board is ST's S2-LP on a shield, and the pins it lands
//! on are the board tree's `RADIO_*`. The bus is bit-banged because it
//! has to be: the shield puts its clock on D3, where no SPI peripheral
//! reaches, while its data lines sit on SPI2's. The part does not care
//! which kind of master clocks it, and a register access at a few
//! hundred kilohertz is far below the 10 MHz it accepts.
//!
//! The frame and sweep arithmetic is `thyra_homelink`'s, generic over
//! the bus, so these commands and the radio node's own image agree
//! about the part by construction rather than by copy.

use board_current as board;
use thyra_drivers::bitbang_spi::BitbangSpi;
use thyra_drivers::s2lp::{S2lp, PARTNUM, VERSION};
use thyra_drivers::stm32h7::gpio::{Input, Output, Pin, Pull};
use thyra_kernel::prelude::*;

/// The radio as this board wires it: three GPIOs for the bus, two of
/// its own.
pub(crate) type Radio = S2lp<BitbangSpi<Output, Output, Input>, Output, Output>;

/// Claim the pins and ask the part who it is.
///
/// Brought up per command rather than held in a static: the shield is
/// optional, a sweep is the only thing here that takes any time, and
/// the 500 us out of shutdown is far below the tick this spends
/// sleeping anyway.
pub(crate) fn radio_up() -> Option<Radio> {
    let sck = Pin::from_ref(board::RADIO_SCK).into_output();
    let mosi = Pin::from_ref(board::RADIO_MOSI).into_output();
    // No pull: the S2-LP drives SDO whenever it is selected, and the
    // line is only read inside a selection.
    let miso = Pin::from_ref(board::RADIO_MISO).into_input(Pull::None);
    let cs = Pin::from_ref(board::RADIO_CS).into_output();
    let sdn = Pin::from_ref(board::RADIO_SDN).into_output();

    let mut radio = S2lp::new(BitbangSpi::new(sck, mosi, miso), cs, sdn);
    radio.power_up(thyra_kernel::sched::sleep);

    let (partnum, version) = radio.device_info();
    if (partnum, version) == (PARTNUM, VERSION) {
        Some(radio)
    } else {
        kprintln!(
            "radio: no S2-LP (read part {partnum:#04x} version {version:#04x}, \
             expected {PARTNUM:#04x}/{VERSION:#04x})"
        );
        None
    }
}

thyra_cmd::command!("radio", "probe the S2-LP on the ARDUINO headers", |_| {
    if let Some(mut r) = radio_up() {
        let (partnum, version) = r.device_info();
        kprintln!("radio: S2-LP present, part {partnum:#04x} version {version:#04x}");
        r.shutdown();
    }
});

thyra_cmd::command!(
    "scan",
    "scan [MHz]: sweep 64 channels from a base (default 433)",
    |args: &str| {
        // A whole number of megahertz is all the argument needs to be:
        // the sweep is 1.76 MHz wide and the step 27 kHz, so the base
        // is a band to look in rather than a frequency to hit.
        let base_mhz: u32 = match args.trim() {
            "" => 433,
            a => match a.parse() {
                Ok(v) => v,
                Err(_) => {
                    kprintln!("scan: '{a}' is not a whole number of MHz");
                    return;
                }
            },
        };
        let base_hz = base_mhz.saturating_mul(1_000_000);

        let Some(mut r) = radio_up() else { return };
        let Some(step) = thyra_homelink::scan_setup(&mut r, base_hz) else {
            // The part takes two bands and nothing between them, so a
            // base outside both is the caller's mistake, not a failure.
            kprintln!("scan: {base_mhz} MHz is outside the part's bands (413-527, 826-1055)");
            r.shutdown();
            return;
        };
        thyra_homelink::scan_sweep(&mut r, base_hz, step);
        r.shutdown();
    }
);

/// How finely the demodulator is sampled, as a bit rate.
///
/// 20 kbps is one sample every 50 us, so the 200-800 us pulses a
/// fixed-code remote in this band sends come out 4 to 16 samples wide:
/// enough to read a timing off, without a FIFO-full covering less than
/// a frame. One 128-byte fill is 1024 samples, about 51 ms.
pub(crate) const SNIFF_BPS: u32 = 20_000;
/// Microseconds per sample, for turning runs into a timing.
pub(crate) const SNIFF_US: u32 = 1_000_000 / SNIFF_BPS;

/// How far above the measured floor counts as a carrier, in dB. The
/// floor sits near -108 at 433 and -127 at 868, and a remote held
/// against the antenna reads -27, so this is not a close call.
pub(crate) const SNIFF_MARGIN: i16 = 20;

/// Put the part in direct OOK receive on one channel.
///
/// The rate is eq. (14)'s general case, not the jitter-free exponent
/// the transmitter uses: the datasheet says that one is transmit-only.
pub(crate) fn listen_on(r: &mut Radio, base_hz: u32, chnum: u8) -> Option<u32> {
    use thyra_drivers::s2lp as s2;
    let step = thyra_homelink::scan_setup(r, base_hz)?;
    r.command(s2::CMD_SABORT);
    r.set_channel(chnum);
    r.set_ook_rx(thyra_homelink::XTAL_HZ, SNIFF_BPS)?;
    // What section 5.4.2 asks for, against a reset value of 14.
    r.set_ook_peak_decay(3);
    r.set_rx_direct_fifo();
    r.command(s2::CMD_FLUSHRXFIFO);
    r.command(s2::CMD_RX);
    thyra_kernel::sched::sleep(2);
    Some(step)
}

/// This channel's noise floor, now.
///
/// The worst of the samples, not the best: the trigger has to sit above
/// the noise the channel actually produces, and the quietest sample of
/// a noisy channel is the reading that guarantees a false start. A raw
/// -146 is the bottom of the register's scale rather than a
/// measurement -- the filter has not settled, which the first entry
/// into RX always shows because it also runs the VCO calibration.
pub(crate) fn measure_floor(r: &mut Radio) -> Option<i16> {
    let mut floor = i16::MIN;
    let mut valid = 0u32;
    for _ in 0..32 {
        let dbm = r.rssi_dbm();
        if dbm > -146 {
            floor = floor.max(dbm);
            valid += 1;
        }
        thyra_kernel::sched::sleep(1);
    }
    (valid > 0).then_some(floor)
}

/// Wait for the channel to carry something, or give up.
///
/// Ungated, an OOK demodulator hands back noise all day and it looks
/// exactly like data, so nothing is captured until this returns.
/// `Err` carries the strongest thing seen while waiting.
pub(crate) fn wait_carrier(r: &mut Radio, trigger: i16, ticks: u32) -> Result<i16, i16> {
    let mut peak = i16::MIN;
    for _ in 0..ticks {
        let dbm = r.rssi_dbm();
        peak = peak.max(dbm);
        if dbm >= trigger {
            return Ok(peak);
        }
        thyra_kernel::sched::sleep(1);
    }
    Err(peak)
}

/// Fill `buf` from the receive FIFO, from now.
pub(crate) fn capture(r: &mut Radio, buf: &mut [u8]) -> usize {
    r.command(thyra_drivers::s2lp::CMD_FLUSHRXFIFO);
    let mut got = 0usize;
    let mut idle = 0u32;
    while got < buf.len() {
        let n = (r.rx_fifo_count() as usize).min(buf.len() - got);
        if n == 0 {
            thyra_kernel::sched::sleep(1);
            idle += 1;
            // A burst can stop mid-fill; what arrived is still a
            // reading, and waiting forever for the rest is not.
            if idle > 200 {
                break;
            }
            continue;
        }
        r.read_fifo(&mut buf[got..got + n]);
        got += n;
    }
    got
}

/// One printable line of run lengths, built without an allocator.
pub(crate) struct Line(pub [u8; 72], pub usize, pub u32);

impl Line {
    pub(crate) fn new() -> Self {
        Line([0; 72], 0, 0)
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.1 == 0
    }
    pub(crate) fn full(&self) -> bool {
        self.2 >= 8
    }
    /// `H420` is 420 us of carrier, `L1260` the same of silence.
    pub(crate) fn push(&mut self, high: bool, us: u32) {
        use core::fmt::Write;
        let _ = write!(self, "{}{us} ", if high { 'H' } else { 'L' });
        self.2 += 1;
    }
    pub(crate) fn as_str(&self) -> &str {
        core::str::from_utf8(&self.0[..self.1]).unwrap_or("")
    }
}

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            if self.1 < self.0.len() {
                self.0[self.1] = b;
                self.1 += 1;
            }
        }
        Ok(())
    }
}

/// Turn a captured bit stream into lines of run lengths, handing each
/// finished line to `emit`.
///
/// Run lengths rather than the bytes: the meaning of this waveform is
/// entirely in how long the carrier stays on and off, and a hex dump of
/// an oversampled stream hides that.
pub(crate) fn runs(data: &[u8], max_runs: u32, mut emit: impl FnMut(&str)) -> u32 {
    if data.is_empty() {
        return 0;
    }
    let mut level = data[0] & 0x80 != 0;
    let mut run = 0u32;
    let mut line = Line::new();
    let mut printed = 0u32;
    for &byte in data {
        for i in (0..8).rev() {
            let bit = byte >> i & 1 == 1;
            if bit == level {
                run += 1;
                continue;
            }
            if printed < max_runs {
                line.push(level, run * SNIFF_US);
                printed += 1;
                if line.full() {
                    emit(line.as_str());
                    line = Line::new();
                }
            }
            level = bit;
            run = 1;
        }
    }
    if !line.is_empty() {
        emit(line.as_str());
    }
    printed
}

thyra_cmd::command!(
    "sniff",
    "sniff [MHz] [ch]: wait for a carrier, then print its pulse widths",
    |args: &str| {
        let mut it = args.split_whitespace();
        let base_mhz: u32 = it.next().map(|a| a.parse().unwrap_or(0)).unwrap_or(433);
        // Channel 32 of the 433 sweep is 433.93 MHz, where fixed-code
        // remotes in this band live.
        let chnum: u8 = it.next().map(|a| a.parse().unwrap_or(32)).unwrap_or(32);
        if base_mhz == 0 {
            return kprintln!("sniff: usage: sniff [MHz] [ch]");
        }
        let base_hz = base_mhz.saturating_mul(1_000_000);

        let Some(mut r) = radio_up() else { return };
        let Some(step) = listen_on(&mut r, base_hz, chnum) else {
            kprintln!("sniff: cannot receive at {base_mhz} MHz on channel {chnum}");
            r.shutdown();
            return;
        };
        let hz = base_hz + step * chnum as u32;
        let Some(floor) = measure_floor(&mut r) else {
            kprintln!("sniff: RSSI never settled; the part did not reach RX");
            r.shutdown();
            return;
        };
        let trigger = floor + SNIFF_MARGIN;
        kprintln!(
            "sniff: {}.{:03} MHz ch {chnum}, floor {floor} dBm, waiting for {trigger} dBm",
            hz / 1_000_000,
            hz % 1_000_000 / 1000
        );

        // Saved whatever the answer is. "Nothing here" is a reading
        // too, and the board is usually powered from something that
        // goes away when the trip does.
        use core::fmt::Write;
        let mut doc = crate::panel::Doc::new();
        let _ = write!(
            doc,
            "sniff {}.{:03} MHz ch {chnum}\ntick {}\nfloor {floor} dBm, trigger {trigger} dBm\n",
            hz / 1_000_000,
            hz % 1_000_000 / 1000,
            thyra_kernel::timer::ticks()
        );

        let peak = match wait_carrier(&mut r, trigger, 10 * thyra_kernel::timer::TICK_HZ as u32) {
            Ok(p) => p,
            Err(p) => {
                kprintln!("sniff: nothing above {trigger} dBm in 10 s (peak {p})");
                let _ = writeln!(doc, "silent: peak {p} dBm in 10 s");
                r.shutdown();
                save_and_say(doc.as_str());
                return;
            }
        };

        let mut buf = [0u8; 128];
        let got = capture(&mut r, &mut buf);
        r.command(thyra_drivers::s2lp::CMD_SABORT);
        r.shutdown();

        kprintln!("sniff: carrier at {peak} dBm; {got} bytes, {SNIFF_US} us per sample");
        let _ = writeln!(doc, "peak {peak} dBm, {SNIFF_US} us per sample, {got} bytes");
        if runs(&buf[..got], 512, |l| {
            kprintln!("sniff: {l}");
            let _ = writeln!(doc, "{l}");
        }) == 0
        {
            kprintln!("sniff: carrier never changed state: a steady tone, not a code");
            let _ = writeln!(doc, "steady tone, not a code");
        }
        save_and_say(doc.as_str());
    }
);

/// Put a capture on the root volume and say where it went.
fn save_and_say(text: &str) {
    match crate::panel::save_capture(text) {
        Some(name) => {
            let name = core::str::from_utf8(&name).unwrap_or("?");
            kprintln!("sniff: saved {}", name.trim_end_matches('\0'));
        }
        None => kprintln!("sniff: NOT SAVED"),
    }
}
