//! PORT: one control word per pin, `PCR[pin]` at `port base + 0x80 +
//! pin * 4`, five ports 0x1000 apart from 0x4011_6000 (the header's
//! `PORTn_BASE_NS` lines; PORT5 sits elsewhere and is not wired
//! here). Fields per NXP's header: PS bit 0 (pull select, 1 up), PE
//! bit 1 (pull enable), MUX [11:8], IBE bit 12.
//!
//! IBE is the one that bites, as DIGIMODE does on the LPC: with the
//! input buffer off a UART receiver or a button reads a constant
//! level forever. NXP's pin tool sets it on every digital pin, output
//! or not, and so does everything here. MUX 0 is the GPIO function on
//! this part, not "pin disabled" as on the older Kinetis.

use core::ptr::write_volatile;

use super::syscon;

const PORT0: usize = 0x4011_6000;
const PCR: usize = 0x80;

const PCR_PS_UP: u32 = 1 << 0;
const PCR_PE: u32 = 1 << 1;
const PCR_MUX_SHIFT: u32 = 8;
const PCR_IBE: u32 = 1 << 12;

#[derive(Clone, Copy)]
pub enum Pull {
    None,
    Down,
    Up,
}

fn word(port: u8, pin: u8) -> *mut u32 {
    assert!(port < 5 && pin < 32);
    (PORT0 + port as usize * 0x1000 + PCR + pin as usize * 4) as *mut u32
}

fn clock(port: u8) {
    // Only the two ports the board's contract uses have gates named
    // here; the others follow in `AHBCLKCTRL0` when a pin on them is
    // first wanted.
    syscon::enable(match port {
        0 => syscon::PORT0,
        1 => syscon::PORT1,
        _ => panic!("port {port}: clock gate not wired"),
    });
}

/// Route a pin to alternate function `func` as a digital pin.
pub fn function(port: u8, pin: u8, func: u8) {
    clock(port);
    unsafe { write_volatile(word(port, pin), ((func as u32 & 0xF) << PCR_MUX_SHIFT) | PCR_IBE) }
}

/// Plain GPIO (function 0) with a pull.
pub fn gpio(port: u8, pin: u8, pull: Pull) {
    clock(port);
    let pull = match pull {
        Pull::None => 0,
        Pull::Down => PCR_PE,
        Pull::Up => PCR_PE | PCR_PS_UP,
    };
    unsafe { write_volatile(word(port, pin), pull | PCR_IBE) }
}

/// Alternate function `func` with a pull, which is what the I3C pins
/// want (NXP's pin table for the sensor bus: function 10, pull-up).
pub fn function_pull(port: u8, pin: u8, func: u8, pull: Pull) {
    clock(port);
    let pull = match pull {
        Pull::None => 0,
        Pull::Down => PCR_PE,
        Pull::Up => PCR_PE | PCR_PS_UP,
    };
    unsafe { write_volatile(word(port, pin), ((func as u32 & 0xF) << PCR_MUX_SHIFT) | pull | PCR_IBE) }
}
