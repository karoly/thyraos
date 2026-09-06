//! ThyraOS hardware abstraction traits.
//!
//! Deliberately our own (dependency-free) rather than `embedded-hal`, but
//! shaped after its conventions so a compatibility shim is mechanical if
//! ecosystem drivers are ever wanted. The semantic difference from bare-MCU
//! HALs: "blocking" in ThyraOS may park the calling thread and wake from an
//! interrupt, so drivers integrate with the scheduler rather than a
//! busy-loop.

#![no_std]

pub mod dt;

/// A push-pull/open-drain digital output.
pub trait OutputPin {
    fn set_high(&mut self);
    fn set_low(&mut self);
    fn set_state(&mut self, high: bool) {
        if high {
            self.set_high()
        } else {
            self.set_low()
        }
    }
    fn toggle(&mut self);
}

/// A digital input.
pub trait InputPin {
    fn is_high(&self) -> bool;
    fn is_low(&self) -> bool {
        !self.is_high()
    }
}

/// Configure `pin` as a push-pull output. Implemented per vendor so the
/// generic [`Led`] can build its pin from a device-tree node without
/// knowing the vendor's `Pin` type. The seam is deliberately this small:
/// only boards whose LED sits on an owned [`OutputPin`] use it (a
/// controller with a single shared GPIO block keeps its own `Led`).
pub trait OutputFromPin {
    fn output_from(pin: dt::PinRef) -> Self;
}

/// An LED that owns its output and its silkscreen polarity, so `on`/`off`
/// mean the lit/dark the board's label promises regardless of whether the
/// pin is active-high or active-low. Every owned-pin vendor's `Led` is
/// this over its own [`OutputPin`]; the board's generated `take_led`
/// calls [`Led::bind`].
pub struct Led<O: OutputPin> {
    out: O,
    active_high: bool,
}

impl<O: OutputPin> Led<O> {
    /// Wrap an already-configured output; drives it off at once, so a
    /// freshly-claimed LED starts dark whatever its polarity.
    pub fn new(out: O, active_high: bool) -> Self {
        let mut led = Led { out, active_high };
        led.off();
        led
    }

    pub fn on(&mut self) {
        self.out.set_state(self.active_high);
    }

    pub fn off(&mut self) {
        self.out.set_state(!self.active_high);
    }

    pub fn toggle(&mut self) {
        self.out.toggle();
    }
}

impl<O: OutputPin + OutputFromPin> Led<O> {
    /// Build from a device-tree LED node (the board contract's entry
    /// point): configure the pin, adopt its polarity.
    pub fn bind(node: dt::LedNode) -> Self {
        Self::new(O::output_from(node.pin), node.active_high)
    }
}

/// Byte-stream transmit (UART-style).
pub trait SerialTx {
    fn write_byte(&mut self, b: u8);
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_byte(b);
        }
    }
}

/// Byte-stream receive (UART-style).
pub trait SerialRx {
    /// Non-blocking: `None` when no byte is pending.
    fn read_byte(&mut self) -> Option<u8>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BusError {
    /// The addressed device declined: an I2C address NACK, a NOR
    /// write-protect refusal. NOT a caller mistake or a signal error.
    Nack,
    /// The transfer completed but with an error: a CRC mismatch, lost
    /// arbitration, an out-of-range request. The operation happened;
    /// its result is bad. (CRC-class storage failures map here, so a
    /// signal-integrity problem never masquerades as a timeout.)
    Bus,
    /// The operation never completed within its patience budget: no
    /// response at all, a dead clock, an absent device.
    Timeout,
}

/// A driver's own storage error, classified for the [`BusError`]
/// vocabulary. The one distinction a block device must preserve is
/// "never completed" from "completed with an error": a data-CRC failure
/// (the signal-integrity class that once cost this project hours) must
/// surface as [`BusError::Bus`], never masquerade as a [`BusError::Timeout`].
/// Drivers keep their own rich error enum (host status snapshots and all)
/// and implement this one bit; [`to_bus_error`] then applies the mapping
/// rule in a single place, so a new storage driver cannot get it subtly
/// wrong.
pub trait BlockError {
    /// True only when the operation never completed (no response, a dead
    /// clock, an absent device). Every completed-but-failed case is false.
    fn is_timeout(&self) -> bool;
}

/// The one storage error-to-[`BusError`] mapping, shared by every block
/// device (see [`BlockError`]).
pub fn to_bus_error<E: BlockError>(e: E) -> BusError {
    if e.is_timeout() {
        BusError::Timeout
    } else {
        BusError::Bus
    }
}

/// An SPI bus in master mode (mode 0 unless the driver states otherwise).
///
/// Chip select is deliberately NOT part of this trait: the device
/// layer (e.g. `spinor`) frames its own multi-part transactions with
/// a GPIO CS, which is the only shape that works for command + payload.
pub trait SpiBus {
    /// Clock `max(tx.len, rx.len)` bytes: once `tx` is exhausted the
    /// bus sends zeros, and incoming bytes are stored only while `rx`
    /// has room (excess is clocked and dropped). This is load-bearing:
    /// `write` sends `transfer(tx, &mut [])` (all output, RX dropped)
    /// and a half-duplex read sends `transfer(&[], rx)` (zeros out,
    /// all input kept). An implementation that does otherwise breaks
    /// every device layer built on it.
    fn transfer(&mut self, tx: &[u8], rx: &mut [u8]) -> Result<(), BusError>;
    fn write(&mut self, tx: &[u8]) -> Result<(), BusError> {
        self.transfer(tx, &mut [])
    }
}

/// An I2C bus in master mode, 7-bit addressing.
pub trait I2cBus {
    fn write(&mut self, addr: u8, bytes: &[u8]) -> Result<(), BusError>;
    fn read(&mut self, addr: u8, buf: &mut [u8]) -> Result<(), BusError>;
    /// Write then repeated-start read (the register-read idiom).
    fn write_read(&mut self, addr: u8, bytes: &[u8], buf: &mut [u8]) -> Result<(), BusError>;
}

/// A 512-byte-block storage device (eMMC, SD, raw NOR behind an FTL...).
/// `lba` counts blocks from the start of the device; partitioning is the
/// filesystem layer's business, not the driver's.
pub trait BlockDevice {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError>;
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError>;
    /// Capacity in 512-byte blocks; 0 when the device cannot say, and
    /// formatting tools then refuse rather than guess.
    fn blocks(&mut self) -> u32 {
        0
    }
}

/// Response shapes an SD, MMC or SDIO host distinguishes: none (CMD0),
/// 48-bit with CRC (R1, R5, R6, R7), 48-bit without (R3, R4: the CRC
/// field is all-ones by design), 48-bit with busy (R1b), 136-bit (R2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SdResponse {
    None,
    Short,
    ShortNoCrc,
    ShortBusy,
    Long,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SdDir {
    Read,
    Write,
}

/// An SD, MMC or SDIO host controller: the bus mechanics under a card.
/// Cards (eMMC, SD, SDIO functions) are written once over this; a host
/// supplies command and data phases, its clock and its bus width, and
/// nothing about any card's protocol. Methods take `&self`: every host
/// here is memory-mapped and keeps its state in its registers.
///
/// A 136-bit response is returned in the specification's bit layout,
/// element 0 holding bits 127..96, so a card decodes CID and CSD by
/// spec bit numbers whatever the host's register order.
pub trait SdHost {
    /// The host's own error, classified for [`BlockError`].
    type Error: BlockError + Copy + core::fmt::Debug;
    /// Reset the host and leave it powered at the identification clock
    /// (about 400 kHz) on a 1-bit bus, init clocks sent.
    fn reset(&self) -> Result<(), Self::Error>;
    /// Wait; cards need milliseconds between identification steps.
    fn delay_ms(&self, ms: u32);
    /// A command with no data phase; the 32-bit response (0 for none).
    fn command(&self, idx: u8, arg: u32, resp: SdResponse) -> Result<u32, Self::Error>;
    /// The last 136-bit response, spec layout (see above).
    fn long_response(&self) -> [u32; 4];
    /// A command with a data phase: `buf` moves as whole blocks of
    /// `block_len` bytes. A host may refuse a shape it cannot do (a
    /// single 512-byte block is the one every host handles).
    fn transfer(&self, idx: u8, arg: u32, dir: SdDir, buf: &mut [u8], block_len: usize) -> Result<u32, Self::Error>;
    /// The bus clock a card asked for; the host rounds down to what it has.
    fn set_clock(&self, hz: u32);
    /// A 4-bit bus, where the host has one (the card side is switched
    /// separately). Hosts without one keep the default no-op.
    fn set_bus_width(&self, four: bool) {
        let _ = four;
    }
}

/// "Nothing answered": the bring-up error for a probe that found no
/// device at all (a floating bus, an empty slot). Classified as a
/// timeout, because nothing completed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NoDevice;

impl BlockError for NoDevice {
    fn is_timeout(&self) -> bool {
        true
    }
}

/// Raw flash as a filesystem for flash wants it: erase blocks, byte
/// granular programming that only clears bits, reads anywhere. The
/// 512-byte [`BlockDevice`] view of the same chip hides the erase
/// block; this one is the erase block.
pub trait Flash {
    /// Erase block size in bytes (a power of two).
    fn block_size(&self) -> u32;
    fn block_count(&self) -> u32;
    fn read(&mut self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), BusError>;
    /// Program `data` at `off` within `block`; the range must lie in
    /// one block and the bytes must currently be erased (or already
    /// hold the bits being written).
    fn program(&mut self, block: u32, off: u32, data: &[u8]) -> Result<(), BusError>;
    fn erase(&mut self, block: u32) -> Result<(), BusError>;
}

/// A clause-22 MDIO station-management bus: the two-wire management
/// side of an ethernet PHY, however the SoC implements the master.
pub trait MdioBus {
    /// Read a PHY register; None when the bus never completes.
    fn read(&mut self, phy: u8, reg: u8) -> Option<u16>;
    fn write(&mut self, phy: u8, reg: u8, value: u16) -> Option<()>;
}

/// A frame-level ethernet device: whole frames in, whole frames out,
/// FCS handled by the hardware on both sides.
pub trait EthDevice {
    /// Queue one frame for transmit; false when the ring is full or
    /// the frame does not fit.
    fn send(&mut self, frame: &[u8]) -> bool;
    /// Take the next received frame into `out` (truncating to fit);
    /// None when nothing is pending.
    fn recv(&mut self, out: &mut [u8]) -> Option<usize>;
}

/// A source of hardware random numbers.
pub trait Rng {
    /// None when the generator faulted (seed error, clock fault) and
    /// recovery did not bring it back. Never returns weak output and
    /// never spins forever: a dead entropy source must not be able to
    /// wedge its caller or be papered over with zeros.
    fn next_u32(&mut self) -> Option<u32>;
    /// Fill `buf`; false if the generator died partway (contents are
    /// then unspecified).
    fn fill(&mut self, buf: &mut [u8]) -> bool {
        let mut chunk = [0u8; 4];
        let mut have = 0;
        for b in buf.iter_mut() {
            if have == 0 {
                match self.next_u32() {
                    Some(v) => chunk = v.to_le_bytes(),
                    None => return false,
                }
                have = 4;
            }
            *b = chunk[4 - have];
            have -= 1;
        }
        true
    }
}

/// Everything a dts-described board crate contains: the generated
/// consts (including the owned-device layer when the tree names its
/// driver family) and the tree itself as a DTB for `BootInfo::dtb`.
/// `env!`/`include!` resolve at the expansion site, so OUT_DIR is the
/// invoking board crate's build output.
#[macro_export]
macro_rules! board_from_dts {
    () => {
        include!(concat!(env!("OUT_DIR"), "/board_dt.rs"));

        /// The board tree as a flattened device tree blob: platforms
        /// hand its address to the kernel as `BootInfo::dtb`, so `/dt`
        /// shows this board exactly as a firmware-passed tree would.
        pub const DTB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/board.dtb"));
    };
}
