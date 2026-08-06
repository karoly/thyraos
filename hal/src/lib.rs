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
    /// Address not acknowledged (I2C) or peer fault.
    Nack,
    /// Lost arbitration / bus busy beyond patience.
    Bus,
    /// Operation timed out.
    Timeout,
}

/// An SPI bus in master mode (mode 0 unless the driver states otherwise).
pub trait SpiBus {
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
    fn next_u32(&mut self) -> u32;
    fn fill(&mut self, buf: &mut [u8]) {
        let mut chunk = [0u8; 4];
        let mut have = 0;
        for b in buf.iter_mut() {
            if have == 0 {
                chunk = self.next_u32().to_le_bytes();
                have = 4;
            }
            *b = chunk[4 - have];
            have -= 1;
        }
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
