//! NXP PFUZE3000 power management IC, over I2C.
//!
//! Only the switching regulators are modelled, and only the parts a
//! CPU frequency change needs: read a rail, set a rail. The PMIC does
//! far more (LDOs, standby sequencing, coin cell charging), all of it
//! set up by the boot firmware and none of it ours to disturb.
//!
//! Which rail feeds what is a property of the *board*, not the PMIC, so
//! nothing here names a rail "the CPU supply". The board makes that
//! call, and states its evidence.

use thyra_hal::{BusError, I2cBus};

/// The PMIC's fixed I2C address.
pub const ADDR: u8 = 0x08;

const DEVICEID: u8 = 0x00;
const REVID: u8 = 0x03;

/// The device id a PFUZE3000 reports. A PFUZE100 answers 0x10 here and
/// has a different voltage table, so the check is not a formality.
pub const DEVICE_ID_PFUZE3000: u8 = 0x30;

/// A switching regulator output.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rail {
    Sw1a,
    Sw1b,
}

impl Rail {
    /// The register holding this rail's normal-mode voltage.
    fn volt_reg(self) -> u8 {
        match self {
            Rail::Sw1a => 0x20,
            Rail::Sw1b => 0x2e,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Rail::Sw1a => "sw1a",
            Rail::Sw1b => "sw1b",
        }
    }
}

/// SW1A and SW1B step in 25 mV from 0.700 V, five bits wide, so the
/// highest code is 1.475 V. These are the bounds of what the part can
/// be *asked* for; what is safe to ask for is the board's business.
pub const STEP_MV: u16 = 25;
pub const MIN_MV: u16 = 700;
pub const MAX_MV: u16 = MIN_MV + STEP_MV * 0x1f;

/// Millivolts for a SW1A/SW1B code. Codes above 0x1f do not exist; the
/// field is five bits, so they cannot be read back either.
pub fn code_to_mv(code: u8) -> u16 {
    MIN_MV + STEP_MV * (code & 0x1f) as u16
}

/// The code for a voltage, or `None` when the part cannot produce it,
/// including when it is not a whole step. Refusing to round is
/// deliberate: silently supplying 25 mV less than a caller asked for is
/// how an under-volted core starts failing intermittently.
pub fn mv_to_code(mv: u16) -> Option<u8> {
    if mv < MIN_MV || mv > MAX_MV || (mv - MIN_MV) % STEP_MV != 0 {
        return None;
    }
    Some(((mv - MIN_MV) / STEP_MV) as u8)
}

pub struct Pfuze3000<B: I2cBus> {
    bus: B,
}

impl<B: I2cBus> Pfuze3000<B> {
    /// Attach to the PMIC, refusing anything that is not one.
    ///
    /// Returns the device and revision ids alongside, because the board
    /// prints them and a human comparing them against what the
    /// bootloader said is the cheapest possible check that this driver
    /// is talking to the right chip on the right bus.
    pub fn new(mut bus: B) -> Result<(Self, u8, u8), BusError> {
        let mut id = [0u8; 1];
        bus.write_read(ADDR, &[DEVICEID], &mut id)?;
        if id[0] != DEVICE_ID_PFUZE3000 {
            return Err(BusError::Bus);
        }
        let mut rev = [0u8; 1];
        bus.write_read(ADDR, &[REVID], &mut rev)?;
        Ok((Pfuze3000 { bus }, id[0], rev[0]))
    }

    pub fn read_reg(&mut self, reg: u8) -> Result<u8, BusError> {
        let mut v = [0u8; 1];
        self.bus.write_read(ADDR, &[reg], &mut v)?;
        Ok(v[0])
    }

    pub fn write_reg(&mut self, reg: u8, val: u8) -> Result<(), BusError> {
        self.bus.write(ADDR, &[reg, val])
    }

    /// A rail's normal-mode voltage in millivolts.
    pub fn rail_mv(&mut self, rail: Rail) -> Result<u16, BusError> {
        Ok(code_to_mv(self.read_reg(rail.volt_reg())?))
    }

    /// Set a rail's normal-mode voltage, preserving the register's
    /// upper bits: only the low five are the voltage.
    ///
    /// The write is read back and compared. A rail that did not take
    /// the value must never be reported as if it had, because the
    /// caller's next move is to raise a clock the rail cannot support.
    pub fn set_rail_mv(&mut self, rail: Rail, mv: u16) -> Result<(), BusError> {
        let code = mv_to_code(mv).ok_or(BusError::Bus)?;
        let reg = rail.volt_reg();
        let old = self.read_reg(reg)?;
        self.write_reg(reg, (old & !0x1f) | code)?;
        match self.read_reg(reg)? & 0x1f == code {
            true => Ok(()),
            false => Err(BusError::Bus),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_voltage_table_starts_at_700_mv_and_steps_by_25() {
        assert_eq!(code_to_mv(0x00), 700);
        assert_eq!(code_to_mv(0x0c), 1000, "the 792 MHz operating point");
        assert_eq!(code_to_mv(0x10), 1100, "the 996 MHz operating point");
        assert_eq!(code_to_mv(0x0d), 1025, "what the bootloader sets for standby");
        assert_eq!(code_to_mv(0x1f), MAX_MV);
        // The field is five bits: a stray upper bit is not a voltage.
        assert_eq!(code_to_mv(0xff), MAX_MV);
    }

    #[test]
    fn a_voltage_off_the_step_grid_has_no_code() {
        for mv in [700u16, 1000, 1100, 1475] {
            assert_eq!(code_to_mv(mv_to_code(mv).expect("on the grid")), mv);
        }
        assert_eq!(mv_to_code(1010), None, "between steps");
        assert_eq!(mv_to_code(699), None, "below the part's floor");
        assert_eq!(mv_to_code(1500), None, "above its ceiling");
    }
}
