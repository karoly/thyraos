//! IOCON: one 32-bit word per pin, `PIO[port][pin]` at
//! `port * 0x80 + pin * 4`. Fields per NXP's header: FUNC [3:0], MODE
//! [5:4] (0 inactive, 1 pull-down, 2 pull-up, 3 repeater), SLEW bit 6,
//! INVERT bit 7, DIGIMODE bit 8, OD bit 9.
//!
//! DIGIMODE is the one that bites: with it clear the pin's digital
//! input is disabled and a UART receiver or a button reads a constant
//! level forever. NXP's pin tool sets it on every digital pin, and so
//! does everything here.

use core::ptr::write_volatile;

use super::syscon;

const IOCON: usize = 0x4000_1000;

const DIGIMODE: u32 = 1 << 8;
const MODE_SHIFT: u32 = 4;

#[derive(Clone, Copy)]
pub enum Pull {
    None = 0,
    Down = 1,
    Up = 2,
}

fn word(port: u8, pin: u8) -> *mut u32 {
    (IOCON + port as usize * 0x80 + pin as usize * 4) as *mut u32
}

/// Route a pin to alternate function `func` as a digital pin.
pub fn function(port: u8, pin: u8, func: u8) {
    syscon::enable(syscon::IOCON);
    unsafe { write_volatile(word(port, pin), (func as u32 & 0xf) | DIGIMODE) }
}

/// Alternate function `func` with a pull, which is what an I2C pin
/// on this board wants (NXP's pin table: the function, a pull-up,
/// digital mode, open drain off).
pub fn function_pull(port: u8, pin: u8, func: u8, pull: Pull) {
    syscon::enable(syscon::IOCON);
    unsafe {
        write_volatile(
            word(port, pin),
            (func as u32 & 0xf) | ((pull as u32) << MODE_SHIFT) | DIGIMODE,
        )
    }
}

/// An analog input: function 0, digital input off, the analog switch
/// closed (`ASW`, bit 10, which revision 1B wants set on every analog
/// pin; UM11126 15.4.2.5 and Table 337).
pub fn analog(port: u8, pin: u8) {
    syscon::enable(syscon::IOCON);
    unsafe { write_volatile(word(port, pin), 1 << 10) }
}

/// Plain digital GPIO (function 0) with a pull.
pub fn gpio(port: u8, pin: u8, pull: Pull) {
    syscon::enable(syscon::IOCON);
    unsafe { write_volatile(word(port, pin), ((pull as u32) << MODE_SHIFT) | DIGIMODE) }
}
