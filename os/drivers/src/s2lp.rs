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

/// `DEVICE_INFO1`, holding the part number.
pub const REG_DEVICE_INFO1: u8 = 0xF0;
/// `DEVICE_INFO0`, holding the version.
pub const REG_DEVICE_INFO0: u8 = 0xF1;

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
}
