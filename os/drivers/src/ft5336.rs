//! FocalTech FT5336 capacitive touch controller, over any [`I2cBus`].
//! Register map from ST's component driver (ft5336_reg.h); the chip
//! needs no init at all: it powers up in working mode and the touch
//! registers are simply there to read.

use thyra_hal::{BusError, I2cBus};

/// 7-bit bus address on the DISCO (silkscreen-verified by `i2cscan`).
pub const ADDR: u8 = 0x38;

const CHIP_ID_REG: u8 = 0xA8;
const CHIP_ID: u8 = 0x51;
const TD_STAT_REG: u8 = 0x02;
const P1_XH_REG: u8 = 0x03;
/// Register stride from one touch point's block to the next.
const POINT_STRIDE: u8 = 6;

pub const MAX_TOUCH: usize = 5;

#[derive(Clone, Copy, Default)]
pub struct Point {
    pub x: u16,
    pub y: u16,
}

/// Whether the chip at `addr` answers with the FT5336 id.
pub fn probe(bus: &mut impl I2cBus) -> Result<bool, BusError> {
    let mut id = [0u8; 1];
    bus.write_read(ADDR, &[CHIP_ID_REG], &mut id)?;
    Ok(id[0] == CHIP_ID)
}

/// Read the active touches into `out`, returning how many are live
/// (0 to [`MAX_TOUCH`]). Coordinates are the panel's native pixel
/// space, 12 bits each.
pub fn touches(bus: &mut impl I2cBus, out: &mut [Point; MAX_TOUCH]) -> Result<usize, BusError> {
    let mut n = [0u8; 1];
    bus.write_read(ADDR, &[TD_STAT_REG], &mut n)?;
    let n = (n[0] & 0x0F) as usize;
    if n == 0 || n > MAX_TOUCH {
        return Ok(0); // 0x0F shows up transiently while a touch lands
    }
    for (i, p) in out.iter_mut().take(n).enumerate() {
        let mut raw = [0u8; 4];
        bus.write_read(ADDR, &[P1_XH_REG + (i as u8) * POINT_STRIDE], &mut raw)?;
        p.x = u16::from(raw[0] & 0x0F) << 8 | u16::from(raw[1]);
        p.y = u16::from(raw[2] & 0x0F) << 8 | u16::from(raw[3]);
    }
    Ok(n)
}
