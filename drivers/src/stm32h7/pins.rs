//! STM32 pin-naming dialect: `pj(2)` is PJ2, `pb(10).af(7)` is PB10 on
//! alternate function 7, using the same names the datasheet and the
//! schematics use.
//! (Generic code sees only the resulting vendor-neutral `PinRef` data.)

use thyra_hal::dt::PinRef;

macro_rules! port_ctor {
    ($($name:ident = $idx:expr),*) => {
        $(pub const fn $name(pin: u8) -> PinRef {
            PinRef::new($idx, pin)
        })*
    };
}
port_ctor!(pa = 0, pb = 1, pc = 2, pd = 3, pe = 4, pf = 5, pg = 6, ph = 7, pi = 8, pj = 9, pk = 10);
