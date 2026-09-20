//! ST's S2-LP sub-1 GHz transceiver, over SPI.
//!
//! Facts are from the datasheet (DS11896 rev 13), cited where they are
//! not obvious:
//!
//! - **SPI mode 0, MSB first**, up to 10 MHz (section 9.1).
//! - **The first byte of every access** carries two bits that matter:
//!   bit 7 says whether the next byte is an address or a command code,
//!   bit 0 says read rather than write, and every other bit must be
//!   zero. That gives exactly three headers, below.
//! - **The part answers with its state.** The two bytes clocked in
//!   while the header goes out are `MC_STATE[1]` and `MC_STATE[0]`, so
//!   every access reports what the radio is doing, for free.
//! - **Addresses auto-increment** while chip select stays low, which is
//!   how a burst reads a block of registers or the FIFO. The FIFO is
//!   address 0xFF.
//! - **SDN must be low in every mode except shutdown** (pin table,
//!   section 5), and coming out of shutdown takes **500 us** to reach
//!   READY (Table 50). Talking to it earlier gets nothing back.

use thyra_hal::{OutputPin, SpiBus};

/// Read registers: address follows, read.
const HEADER_READ: u8 = 0x01;
/// Write registers: address follows, write.
const HEADER_WRITE: u8 = 0x00;
/// Send a command: a command code follows.
const HEADER_COMMAND: u8 = 0x80;

/// `SYNT3`: charge pump current, band select, and `SYNT[27:24]`.
pub const REG_SYNT3: u8 = 0x05;
/// `CHSPACE`, the channel spacing word.
pub const REG_CHSPACE: u8 = 0x0C;
/// `CHNUM`, the channel index multiplied by the spacing.
pub const REG_CHNUM: u8 = 0x0D;
/// `CHFLT`, the RX channel filter as mantissa and exponent.
pub const REG_CHFLT: u8 = 0x13;
/// `MOD4`/`MOD3`, the data rate mantissa.
pub const REG_MOD4: u8 = 0x0E;
/// `MOD2`: modulation type in 7:4, data rate exponent in 3:0.
pub const REG_MOD2: u8 = 0x10;
/// `PCKTCTRL3`, whose 1:0 select the RX data source.
pub const REG_PCKTCTRL3: u8 = 0x2E;
/// `PCKTCTRL1`, whose 3:2 select the TX data source.
pub const REG_PCKTCTRL1: u8 = 0x30;
/// `PA_POWER8`, the output power level slot ST's own configurations
/// write.
pub const REG_PA_POWER8: u8 = 0x5A;
/// `PA_POWER7`, the slot `PA_LEVEL_MAX_IDX` = 7 selects.
pub const REG_PA_POWER7: u8 = 0x5B;
/// `PA_POWER0`: ramping control and the level index, not a level.
pub const REG_PA_POWER0: u8 = 0x62;
/// `PA_CONFIG1`, carrying `FIR_EN` and the FIR's configuration.
pub const REG_PA_CONFIG1: u8 = 0x63;
/// `TX_FIFO_STATUS`, the number of elements in the TX FIFO.
pub const REG_TX_FIFO_STATUS: u8 = 0x8F;
/// `RX_FIFO_STATUS`, the number of elements waiting to be read.
pub const REG_RX_FIFO_STATUS: u8 = 0x90;
/// `MC_STATE0`, whose bits 7:1 are the state machine's state.
pub const REG_MC_STATE0: u8 = 0x8E;
/// `RSSI_LEVEL_RUN`, the continuous output of the RSSI filter.
pub const REG_RSSI_LEVEL_RUN: u8 = 0xEF;
/// `DEVICE_INFO1`, holding the part number.
pub const REG_DEVICE_INFO1: u8 = 0xF0;
/// `DEVICE_INFO0`, holding the version.
pub const REG_DEVICE_INFO0: u8 = 0xF1;

/// Both FIFOs live at this address; it does not auto-increment.
pub const REG_FIFO: u8 = 0xFF;

/// Start transmitting; valid only from READY.
pub const CMD_TX: u8 = 0x60;
/// Start receiving; valid only from READY.
pub const CMD_RX: u8 = 0x61;
/// Go to READY; valid from STANDBY, SLEEP or LOCK.
pub const CMD_READY: u8 = 0x62;
/// Empty the TX FIFO; valid from any state.
pub const CMD_FLUSHTXFIFO: u8 = 0x72;
/// Empty the RX FIFO; valid from any state.
pub const CMD_FLUSHRXFIFO: u8 = 0x71;
/// Leave TX or RX for READY; valid only from TX or RX.
pub const CMD_SABORT: u8 = 0x67;

/// Radio in ready state.
pub const STATE_READY: u8 = 0x00;
/// High precision LO signal available.
pub const STATE_LOCKON: u8 = 0x0C;
/// Error state, a failure in the LOCK operation.
pub const STATE_LOCKST: u8 = 0x14;
/// Radio in receiver mode.
pub const STATE_RX: u8 = 0x30;
/// Radio in transmitter mode.
pub const STATE_TX: u8 = 0x5C;

/// `MOD_TYPE` for amplitude modulation, which is OOK when the level a
/// zero transmits at is off.
pub const MOD_TYPE_ASK_OOK: u8 = 5;

/// The data rate exponent that selects eq. (14)'s third case,
/// `fdig / (8 * DATARATE_M)`.
///
/// Every other exponent runs the modulator off a fractional clock
/// divider, which the datasheet says carries jitter; this one does not,
/// and it is transmit-only. A waveform whose meaning is in its edge
/// timings wants the jitter-free one.
pub const DATARATE_E_JITTER_FREE: u8 = 15;

/// The mantissa placing the jitter-free rate at `bps`, by eq. (14):
/// `DATARATE_M = fdig / (8 * DataRate)`.
///
/// `fdig` is half the crystal above 26 MHz, which is the case this
/// board is in and the only one this helper covers.
pub fn datarate_mantissa(xtal_hz: u32, bps: u32) -> u16 {
    ((xtal_hz / 2) / (8 * bps)) as u16
}

/// The mantissa and exponent placing the *general* rate at `bps`, by
/// eq. (14)'s second case: `DataRate = fdig * (2^16 + M) * 2^E / 2^33`.
///
/// The jitter-free case ([`DATARATE_E_JITTER_FREE`]) is transmit-only,
/// so a receiver has to come here. `E` is chosen as the one that puts
/// `2^16 + M` inside the 16 bits the mantissa has; every rate in this
/// part's range has exactly one.
pub fn datarate_words(xtal_hz: u32, bps: u32) -> Option<(u16, u8)> {
    let fdig = (xtal_hz / 2) as u64;
    if fdig == 0 || bps == 0 {
        return None;
    }
    for e in 1..15u8 {
        let den = fdig << e;
        // Rounded, because the nearest representable rate is what the
        // caller wants and truncation can drop it out of range.
        let ratio = (((bps as u64) << 33) + den / 2) / den;
        if (65536..=131071).contains(&ratio) {
            return Some(((ratio - 65536) as u16, e));
        }
    }
    None
}

/// `RSSI_FLT`, whose top nibble the demodulator reads as the OOK peak
/// decay.
///
/// The datasheet names this field twice and differently: the register
/// table calls bits 7:4 the gain of the RSSI filter, while section
/// 5.4.2 says "OOK/ASK demodulation is controlled by the
/// OOK_PEAK_DECAY parameter (recommended value is 3) in the RSSI_FLT
/// register". They are the same four bits, and 3 is the value that
/// text asks for.
pub const REG_RSSI_FLT: u8 = 0x17;

/// The out-of-loop synthesizer divider `B`, eq. (8): which one is legal
/// follows from the frequency, and picking the wrong one does not
/// reach the band at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    /// 826 to 1055 MHz, `B` = 4, `BS` = 0.
    High,
    /// 413 to 527 MHz, `B` = 8, `BS` = 1.
    Middle,
}

impl Band {
    /// The band holding `hz`, or `None` outside both.
    pub fn of(hz: u32) -> Option<Self> {
        match hz {
            413_000_000..=527_000_000 => Some(Self::Middle),
            826_000_000..=1_055_000_000 => Some(Self::High),
            _ => None,
        }
    }

    const fn b(self) -> u32 {
        match self {
            Self::High => 4,
            Self::Middle => 8,
        }
    }

    const fn bs(self) -> u8 {
        match self {
            Self::High => 0,
            Self::Middle => 1,
        }
    }
}

/// The `SYNT` word placing the base frequency at `hz`, by eq. (7)
/// solved for SYNT:
///
/// ```text
/// SYNT = hz * (B/2) * D * 2^20 / fxo
/// ```
///
/// `D` is 1, the reset state of `REFDIV`. The multiply overflows 32
/// bits for every frequency this part can reach, so it is done in 64;
/// it runs once per retune, not once per channel.
pub fn synt_word(hz: u32, xtal_hz: u32, band: Band) -> u32 {
    let n = hz as u64 * (band.b() as u64 / 2) * (1 << 20);
    (n / xtal_hz as u64) as u32
}

/// Hertz per channel, from eq. (6): `CHSPACE * fxo / 2^15`.
///
/// The shift is split either side of the multiply so the product
/// cannot overflow 32 bits at the largest crystal and spacing the part
/// takes, which keeps a 64-bit divide out of an image this size.
pub fn channel_step(xtal_hz: u32, chspace: u8) -> u32 {
    ((xtal_hz >> 5) * chspace as u32) >> 10
}

/// What a working S2-LP answers with: part number 0x03, version 0xC1
/// (datasheet register table).
pub const PARTNUM: u8 = 0x03;
pub const VERSION: u8 = 0xC1;

/// The two `MC_STATE` bytes every access returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub mc_state1: u8,
    pub mc_state0: u8,
}

impl State {
    /// The state machine's current state, one of the `STATE_*` codes.
    /// It sits in `MC_STATE0[7:1]`.
    pub fn state(self) -> u8 {
        self.mc_state0 >> 1
    }
}

/// The radio, the bus it sits on, and the two pins that are its own.
///
/// Generic over all three: the bus because this part is an SPI device
/// and nothing about it is one MCU's, the pins because chip select and
/// shutdown are ordinary GPIOs whose type belongs to the board. Chip
/// select is held here rather than by the bus, for the reason
/// [`SpiBus`] gives: a register access is several transfers inside one
/// selection.
pub struct S2lp<B: SpiBus, CS: OutputPin, SDN: OutputPin> {
    spi: B,
    cs: CS,
    sdn: SDN,
}

impl<B: SpiBus, CS: OutputPin, SDN: OutputPin> S2lp<B, CS, SDN> {
    /// Take the pins, leaving the part selected by nobody and held in
    /// shutdown, which is where it wakes anyway.
    pub fn new(spi: B, mut cs: CS, mut sdn: SDN) -> Self {
        cs.set_high(); // chip select idles high
        sdn.set_high(); // and the radio stays down until asked
        Self { spi, cs, sdn }
    }

    /// Bring the part out of shutdown and wait for it to be ready.
    ///
    /// The wait is the datasheet's 500 us, spent sleeping rather than
    /// spinning so the core can idle: this runs once at boot and the
    /// kernel has a tick.
    pub fn power_up(&mut self, delay_ms: impl Fn(u32)) {
        self.sdn.set_low();
        delay_ms(2); // 500 us in the datasheet, rounded up to a tick or two
    }

    /// Put it back in shutdown, where it draws nothing.
    pub fn shutdown(&mut self) {
        self.sdn.set_high();
    }

    fn begin(&mut self, header: u8, addr_or_cmd: u8) -> State {
        self.cs.set_low();
        let mut status = [0u8; 2];
        let _ = self.spi.transfer(&[header, addr_or_cmd], &mut status);
        State { mc_state1: status[0], mc_state0: status[1] }
    }

    fn end(&mut self) {
        self.cs.set_high();
    }

    /// Read `buf.len()` registers starting at `addr` (the address
    /// auto-increments), returning the state the part reported.
    pub fn read(&mut self, addr: u8, buf: &mut [u8]) -> State {
        let state = self.begin(HEADER_READ, addr);
        // Anything clocked out during a read is ignored by the part, so
        // the bus sends its own zeros.
        let _ = self.spi.transfer(&[], buf);
        self.end();
        state
    }

    /// Write `data` to registers starting at `addr`.
    pub fn write(&mut self, addr: u8, data: &[u8]) -> State {
        let state = self.begin(HEADER_WRITE, addr);
        let _ = self.spi.write(data);
        self.end();
        state
    }

    /// Send a command code.
    pub fn command(&mut self, code: u8) -> State {
        let state = self.begin(HEADER_COMMAND, code);
        self.end();
        state
    }

    /// One register.
    pub fn read_reg(&mut self, addr: u8) -> u8 {
        let mut b = [0u8; 1];
        self.read(addr, &mut b);
        b[0]
    }

    /// The part number and version, which is the first thing worth
    /// asking: it proves the bus, the chip select, the clock polarity
    /// and that the part is out of shutdown, all at once.
    ///
    /// The two registers are adjacent, so one burst reads both.
    pub fn device_info(&mut self) -> (u8, u8) {
        let mut b = [0u8; 2];
        self.read(REG_DEVICE_INFO1, &mut b);
        (b[0], b[1])
    }

    /// Whether [`device_info`](Self::device_info) answered with what
    /// the datasheet says an S2-LP answers.
    pub fn present(&mut self) -> bool {
        self.device_info() == (PARTNUM, VERSION)
    }

    /// Point the synthesizer at `hz`, and set the charge pump current
    /// `cp_isel` that its VCO frequency calls for.
    ///
    /// `cp_isel` is the caller's to get right: it belongs to the VCO
    /// frequency (`hz * B`) and the crystal, by Table 37, and this
    /// function does not derive it. A value meant for another part of
    /// the range gives a marginal lock rather than a failure, which is
    /// the kind of wrong that looks like working.
    ///
    /// Returns `None` for a frequency in neither band. `SYNT3` carries
    /// the charge pump current, the band select and the top four bits
    /// of the word, so all of it is one burst of four registers.
    pub fn set_base_frequency(&mut self, hz: u32, xtal_hz: u32, cp_isel: u8) -> Option<Band> {
        let band = Band::of(hz)?;
        let synt = synt_word(hz, xtal_hz, band);
        let synt3 = (cp_isel & 0x7) << 5 | band.bs() << 4 | (synt >> 24) as u8 & 0x0F;
        self.write(
            REG_SYNT3,
            &[synt3, (synt >> 16) as u8, (synt >> 8) as u8, synt as u8],
        );
        Some(band)
    }

    /// The channel spacing word; the channel step is
    /// [`channel_step`] hertz.
    pub fn set_channel_space(&mut self, chspace: u8) {
        self.write(REG_CHSPACE, &[chspace]);
    }

    /// The channel index, counted from the base frequency in steps of
    /// the spacing.
    pub fn set_channel(&mut self, chnum: u8) {
        self.write(REG_CHNUM, &[chnum]);
    }

    /// The RX channel filter, as the mantissa and exponent of Table 44.
    pub fn set_channel_filter(&mut self, m: u8, e: u8) {
        self.write(REG_CHFLT, &[(m & 0x0F) << 4 | (e & 0x0F)]);
    }

    /// The running RSSI in dBm.
    ///
    /// The register counts 1 dB steps from 0 at -146 dBm (section
    /// 5.5.8.1), so the conversion is a subtraction and the result is
    /// signed. Valid only while the part is in RX and the filter has
    /// settled.
    pub fn rssi_dbm(&mut self) -> i16 {
        self.read_reg(REG_RSSI_LEVEL_RUN) as i16 - 146
    }

    /// Amplitude modulation at a jitter-free `bps`, for sending a
    /// waveform whose meaning is in its edge timings.
    ///
    /// `MOD4`/`MOD3` take the mantissa and `MOD2` the type and the
    /// exponent, and the three are adjacent, so it is one burst.
    /// The exponent is eq. (14)'s jitter-free case, which the datasheet
    /// states is transmit-only, so this rate is not the one to receive
    /// at: see `DATARATE_E_JITTER_FREE`.
    pub fn set_ook_tx(&mut self, xtal_hz: u32, bps: u32) {
        let m = datarate_mantissa(xtal_hz, bps);
        self.write(REG_MOD4, &[(m >> 8) as u8, m as u8]);
        self.write(
            REG_MOD2,
            &[MOD_TYPE_ASK_OOK << 4 | DATARATE_E_JITTER_FREE],
        );
    }

    /// Take transmit data straight from the TX FIFO, bypassing the
    /// packet handler entirely.
    ///
    /// The alternative direct source is a GPIO, but that one is clocked
    /// by the part and sampled on its own clock's rising edge, so it
    /// makes the caller keep time; out of the FIFO the part's own baud
    /// generator does, which is the point of the jitter-free rate.
    pub fn set_tx_direct_fifo(&mut self) {
        let v = self.read_reg(REG_PCKTCTRL1) & !0x0C | 1 << 2;
        self.write(REG_PCKTCTRL1, &[v]);
    }

    /// The modulation and a receive data rate the part can actually
    /// demodulate at.
    ///
    /// Not [`Self::set_ook_tx`]: that one's exponent is eq. (14)'s
    /// jitter-free case, which the datasheet states is for
    /// transmission only. Returns `None` for a rate outside what the
    /// mantissa can express.
    pub fn set_ook_rx(&mut self, xtal_hz: u32, bps: u32) -> Option<()> {
        let (m, e) = datarate_words(xtal_hz, bps)?;
        self.write(REG_MOD4, &[(m >> 8) as u8, m as u8]);
        self.write(REG_MOD2, &[MOD_TYPE_ASK_OOK << 4 | e]);
        Some(())
    }

    /// The OOK peak decay, which section 5.4.2 says demodulation is
    /// controlled by and recommends at 3. Reset leaves it at 14.
    pub fn set_ook_peak_decay(&mut self, decay: u8) {
        let v = self.read_reg(REG_RSSI_FLT) & 0x0F | (decay & 0x0F) << 4;
        self.write(REG_RSSI_FLT, &[v]);
    }

    /// Put received bits straight into the RX FIFO, likewise unpacked.
    ///
    /// `RX_MODE` is bits 5:4, where `TXSOURCE` is 3:2 in its own
    /// register; 1:0 here select the preamble pattern, and writing the
    /// mode there leaves the receiver in normal mode with nothing ever
    /// reaching the FIFO.
    pub fn set_rx_direct_fifo(&mut self) {
        let v = self.read_reg(REG_PCKTCTRL3) & !0x30 | 1 << 4;
        self.write(REG_PCKTCTRL3, &[v]);
    }

    /// The transmit power level, and the PA path an OOK modulator needs.
    ///
    /// The datasheet's own text and ST's exported configurations
    /// disagree about which slot a level lands in: the text selects
    /// `PA_POWER[PA_LEVEL_MAX_IDX]`, which at index 7 is `PA_POWER7`,
    /// while ST writes `PA_POWER8`. Both get the level, so it does not
    /// matter which one the part reads.
    ///
    /// `PA_POWER[0]` is left at its reset zero, which is what selects
    /// OOK over ASK: section 5.4.2 makes the zero level the PA off.
    pub fn set_tx_power(&mut self, level: u8) {
        self.write(REG_PA_POWER8, &[level & 0x7F]);
        self.write(REG_PA_POWER7, &[level & 0x7F]);
        // Ramping clear, level index 7, and PA_MAXDBM CLEAR.
        //
        // Ramping is what makes amplitude modulation ASK rather than
        // OOK: section 5.6.1 says OOK switches abruptly between no
        // power and maximum, and that this is what PA_RAMP_EN = 0
        // means.
        //
        // PA_MAXDBM is the part's reset state and asks the PA for its
        // maximum. It is cleared here because a modulator that has to
        // key the PA off for a zero cannot also be told to hold it at
        // maximum, and because ST's own exported configuration for
        // this board clears it (UM2149 writes 0x07 here, not the reset
        // 0x47). The level then reaches the PA instead of being
        // bypassed, which is the point of writing one.
        self.write(REG_PA_POWER0, &[0x07]);
        // The FIR out of the data path.
        //
        // `PA_CONFIG1` comes out of reset at 0x03, so FIR_EN is SET,
        // while DIG_SMOOTH_EN in PA_POWER0 is clear. Section 5.4.2.1
        // says that combination is not a configuration: "when the
        // FIR_EN bit is 1, the DIG_SMOOTH_EN must be set to 1",
        // because DIG_SMOOTH_EN is what generates TX_DATA, the FIR's
        // input. Enabled with nothing feeding it, the filter sits in
        // the OOK path with no signal through it.
        //
        // Off rather than fed: ST's configuration clears FIR_EN
        // (0x01), and smoothing an edge is the opposite of what a
        // waveform carrying its meaning in edge timings wants.
        self.write(REG_PA_CONFIG1, &[0x01]);
    }

    /// Push bytes into a FIFO. The address does not auto-increment,
    /// which is what makes a FIFO a FIFO.
    pub fn write_fifo(&mut self, data: &[u8]) {
        self.write(REG_FIFO, data);
    }

    /// Pull bytes out of a FIFO, which does not auto-increment.
    pub fn read_fifo(&mut self, buf: &mut [u8]) {
        self.read(REG_FIFO, buf);
    }

    /// How many bytes have arrived and not been read.
    pub fn rx_fifo_count(&mut self) -> u8 {
        self.read_reg(REG_RX_FIFO_STATUS)
    }

    /// How many bytes are still waiting to go out.
    pub fn tx_fifo_count(&mut self) -> u8 {
        self.read_reg(REG_TX_FIFO_STATUS)
    }

    /// The state machine's current state, one of the `STATE_*` codes.
    ///
    /// Read from the register rather than from the status bytes of
    /// some earlier access, which report the state as it was when that
    /// access went out.
    pub fn state(&mut self) -> u8 {
        self.read_reg(REG_MC_STATE0) >> 1
    }
}
