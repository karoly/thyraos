//! nRF53-family peripheral drivers (nRF5340 application core, secure
//! peripheral addresses). GPIO and the board-device layer today;
//! UARTE, GPIOTE wakeups and the network core are future work. The
//! console on the only nRF53 board in the tree is RTT
//! ([`crate::rtt`]), which needs no peripheral at all.

pub mod ble_ll;
pub mod board_devices;
pub mod gpio;
pub mod pwm;
pub mod radio;
pub mod saadc;
