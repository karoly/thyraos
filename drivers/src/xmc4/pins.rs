//! XMC pin-naming dialect: `p1(5)` is P1.5, `p5(9).af(2)` routes ALT2;
//! these are the names the Infineon datasheet uses. Produces the same neutral
//! `PinRef` data as every other vendor dialect.

use thyra_hal::dt::PinRef;

macro_rules! port_ctor {
    ($($name:ident = $idx:expr),*) => {
        $(pub const fn $name(pin: u8) -> PinRef {
            PinRef::new($idx, pin)
        })*
    };
}
port_ctor!(p0 = 0, p1 = 1, p2 = 2, p3 = 3, p4 = 4, p5 = 5, p6 = 6,
           p14 = 14, p15 = 15);
