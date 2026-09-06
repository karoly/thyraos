//! i.MX7 I2C master, polled, 7-bit addressing.
//!
//! The controller is the long-lived i.MX21 design: five 16-bit
//! registers and a status bit per event. Everything here is polled;
//! the only user so far is the PMIC, which is a handful of bytes at
//! boot and on demand, and an interrupt path would cost more than it
//! saves.
//!
//! **The bus divider is inherited, not programmed.** The previous boot
//! stage brings this bus up to talk to the PMIC, so the pads, the
//! clock root and `IFDR` are already right when ThyraOS starts, in the
//! same way UART5 is already clocked and muxed. Recomputing the
//! divider would mean modelling the CCM's I2C root, and getting it
//! wrong is silent: the bytes still move, just at the wrong rate. The
//! divider is checked rather than trusted, see [`I2c::new`].

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{BusError, I2cBus};

// Register offsets. Every register is 16 bits wide.
const IFDR: usize = 0x04;
const I2CR: usize = 0x08;
const I2SR: usize = 0x0c;
const I2DR: usize = 0x10;

// I2CR bits.
const IEN: u16 = 1 << 7; // module enable
const MSTA: u16 = 1 << 5; // master mode; 0 -> 1 sends START, 1 -> 0 sends STOP
const MTX: u16 = 1 << 4; // transmit direction
const TXAK: u16 = 1 << 3; // send NAK for the byte being received
const RSTA: u16 = 1 << 2; // repeated START, self-clearing

// I2SR bits.
const IBB: u16 = 1 << 5; // bus busy
const IAL: u16 = 1 << 4; // arbitration lost, write 0 to clear
const IIF: u16 = 1 << 1; // interrupt flag, write 0 to clear
const RXAK: u16 = 1 << 0; // 1 = the slave did NOT acknowledge

/// Polls before a wait gives up. The controller answers within a byte
/// time, so this only has to outlast the slowest plausible bus
/// (100 kHz, so 90 us a byte) by a wide margin without letting a stuck
/// bus wedge a task for ever.
const SPINS: u32 = 200_000;

pub struct I2c {
    base: usize,
}

impl I2c {
    /// Take over an already-configured bus.
    ///
    /// Returns `None` when `IFDR` reads zero, which is the divider the
    /// controller powers up with and not one any bootloader would
    /// choose. That is the cheap tell that nothing has configured this
    /// bus, and a caller that proceeded anyway would be clocking a
    /// slave at some tens of megahertz.
    ///
    /// # Safety
    /// `base` must be this SoC's I2C block, and no other code may drive
    /// the same controller.
    pub unsafe fn new(base: usize) -> Option<Self> {
        let bus = I2c { base };
        (bus.r(IFDR) != 0).then_some(bus)
    }

    fn r(&self, off: usize) -> u16 {
        // SAFETY: `base` is a valid MMIO block by the constructor's
        // contract, and every offset here is inside it.
        unsafe { read_volatile((self.base + off) as *const u16) }
    }

    fn w(&self, off: usize, v: u16) {
        // SAFETY: as `r`.
        unsafe { write_volatile((self.base + off) as *mut u16, v) }
    }

    /// Wait for the interrupt flag, clear it, and report whether the
    /// slave acknowledged.
    fn wait_byte(&self) -> Result<bool, BusError> {
        for _ in 0..SPINS {
            let sr = self.r(I2SR);
            if sr & IAL != 0 {
                // Someone else drove the bus. Clear the latch so the
                // next transfer is not judged by this one's wreckage.
                self.w(I2SR, sr & !IAL);
                self.stop();
                // "Completed with an error", not "never completed":
                // another master was talking and this transfer's bytes
                // are wrong rather than missing.
                return Err(BusError::Bus);
            }
            if sr & IIF != 0 {
                self.w(I2SR, sr & !IIF);
                return Ok(sr & RXAK == 0);
            }
        }
        self.stop();
        Err(BusError::Timeout)
    }

    fn wait_idle(&self) -> Result<(), BusError> {
        for _ in 0..SPINS {
            if self.r(I2SR) & IBB == 0 {
                return Ok(());
            }
        }
        Err(BusError::Timeout)
    }

    fn wait_busy(&self) -> Result<(), BusError> {
        for _ in 0..SPINS {
            if self.r(I2SR) & IBB != 0 {
                return Ok(());
            }
        }
        Err(BusError::Timeout)
    }

    fn stop(&self) {
        // Dropping MSTA sends STOP. Leaving the module enabled costs
        // nothing and keeps the next transfer's start-up short.
        self.w(I2CR, IEN);
        let _ = self.wait_idle();
    }

    /// Enable the module, claim the bus and address the slave.
    fn start(&self, addr: u8, read: bool) -> Result<(), BusError> {
        self.w(I2CR, IEN);
        self.wait_idle()?;
        self.w(I2SR, 0);
        // MSTA while enabled emits START; MTX because an address byte
        // is always transmitted, whichever way the data will go.
        self.w(I2CR, IEN | MSTA | MTX);
        self.wait_busy()?;
        self.address(addr, read)
    }

    /// Put an address byte on the wire and require an acknowledgement.
    fn address(&self, addr: u8, read: bool) -> Result<(), BusError> {
        self.w(I2DR, ((addr as u16) << 1) | read as u16);
        match self.wait_byte()? {
            true => Ok(()),
            false => {
                self.stop();
                Err(BusError::Nack)
            }
        }
    }

    fn write_bytes(&self, bytes: &[u8]) -> Result<(), BusError> {
        for &b in bytes {
            self.w(I2DR, b as u16);
            if !self.wait_byte()? {
                self.stop();
                return Err(BusError::Nack);
            }
        }
        Ok(())
    }

    /// Read `buf` and finish the transfer.
    ///
    /// Two things have to happen before the data register is read, not
    /// after: the acknowledge for the *next* byte is chosen here, and
    /// the STOP for the last one is set up before its read releases the
    /// bus. Get the order wrong and the controller clocks one byte too
    /// many out of the slave.
    fn read_bytes(&self, buf: &mut [u8]) -> Result<(), BusError> {
        // Switch to receive. A one-byte read must NAK from the start,
        // because its only byte is also its last.
        let one = buf.len() == 1;
        self.w(I2CR, IEN | MSTA | if one { TXAK } else { 0 });
        // The first read of I2DR only starts the clocking; its value is
        // the address phase's leftover.
        let _ = self.r(I2DR);

        for i in 0..buf.len() {
            self.wait_byte()?;
            if i + 2 == buf.len() {
                // The next byte is the last: NAK it.
                self.w(I2CR, IEN | MSTA | TXAK);
            } else if i + 1 == buf.len() {
                // This read releases the bus, so STOP first.
                self.w(I2CR, IEN);
            }
            buf[i] = self.r(I2DR) as u8;
        }
        let _ = self.wait_idle();
        Ok(())
    }
}

impl I2cBus for I2c {
    fn write(&mut self, addr: u8, bytes: &[u8]) -> Result<(), BusError> {
        self.start(addr, false)?;
        let r = self.write_bytes(bytes);
        self.stop();
        r
    }

    fn read(&mut self, addr: u8, buf: &mut [u8]) -> Result<(), BusError> {
        if buf.is_empty() {
            return Ok(());
        }
        self.start(addr, true)?;
        let r = self.read_bytes(buf);
        if r.is_err() {
            self.stop();
        }
        r
    }

    fn write_read(&mut self, addr: u8, bytes: &[u8], buf: &mut [u8]) -> Result<(), BusError> {
        if buf.is_empty() {
            return self.write(addr, bytes);
        }
        self.start(addr, false)?;
        if let Err(e) = self.write_bytes(bytes) {
            self.stop();
            return Err(e);
        }
        // Repeated START: turn the bus around without releasing it, so
        // no other master can slip in between the register number and
        // the value it selects.
        self.w(I2CR, IEN | MSTA | MTX | RSTA);
        if let Err(e) = self.address(addr, true) {
            self.stop();
            return Err(e);
        }
        let r = self.read_bytes(buf);
        if r.is_err() {
            self.stop();
        }
        r
    }
}
