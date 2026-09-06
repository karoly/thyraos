//! Bit-banged SPI master over three GPIOs (SCK, MOSI, MISO), mode 0,
//! MSB first. For boards whose SPI peripheral is unavailable or awkward
//! for a simple bring-up: the nRF5340's SPIM is EasyDMA-only, so a plain
//! poll-a-register SPI is not on offer, and toggling GPIOs is the
//! trivially-correct way to talk to a NOR flash for the file layer.
//!
//! Slow by nature (a handful of register writes per bit), which is fine
//! for a block device: the FAT layer's throughput floor is the flash's
//! own erase time, not the bus. Chip select is deliberately NOT here:
//! the device layer frames its own transactions (see [`crate::spinor`]),
//! exactly as it does over a real [`thyra_hal::SpiBus`].

use thyra_hal::{BusError, InputPin, OutputPin, SpiBus};

/// A bit-banged bus over three already-configured pins: `sck`/`mosi` are
/// outputs, `miso` an input. Generic over the pin types, so any board's
/// GPIO works.
pub struct BitbangSpi<SCK, MOSI, MISO> {
    sck: SCK,
    mosi: MOSI,
    miso: MISO,
}

impl<SCK: OutputPin, MOSI: OutputPin, MISO: InputPin> BitbangSpi<SCK, MOSI, MISO> {
    /// Mode 0: the clock idles low, so drive it there before the first
    /// transaction.
    pub fn new(mut sck: SCK, mosi: MOSI, miso: MISO) -> Self {
        sck.set_low();
        Self { sck, mosi, miso }
    }
}

impl<SCK: OutputPin, MOSI: OutputPin, MISO: InputPin> SpiBus for BitbangSpi<SCK, MOSI, MISO> {
    fn transfer(&mut self, tx: &[u8], rx: &mut [u8]) -> Result<(), BusError> {
        // Full-duplex clocking of max(tx, rx) bytes, per the trait: once
        // `tx` runs out the line sends zeros, and RX past `rx`'s end is
        // clocked but dropped.
        for i in 0..tx.len().max(rx.len()) {
            let out = tx.get(i).copied().unwrap_or(0);
            let mut inb = 0u8;
            for bit in (0..8).rev() {
                // Mode 0: MOSI set up while the clock is low, then the
                // rising edge clocks it out and latches MISO in.
                self.mosi.set_state(out & (1 << bit) != 0);
                self.sck.set_high();
                inb = (inb << 1) | self.miso.is_high() as u8;
                self.sck.set_low();
            }
            if let Some(slot) = rx.get_mut(i) {
                *slot = inb;
            }
        }
        Ok(())
    }
}
