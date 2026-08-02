//! The board this image is being built for — a facade the platform crate
//! selects via a cargo feature, so examples and libraries write
//! `use board_current as board;` and never name a concrete board.
//!
//! **Board contract**: for the shared examples to compile, a board
//! re-exported here provides (as applicable): `CONSOLE`/`CONSOLE_TX`/`_RX`,
//! `LED_GREEN`/`LED_RED` + `take_led_*`, `USER_BUTTON` + `take_user_button`,
//! `Board::take`, `SHARED_SRAM`/`LOG_RING_OFF`/`APP_IPC_OFF`. Boards
//! without a device simply omit it — consumers gate on what they use.

#![no_std]
// Exactly one board feature is active in any real image (the platform
// selects it); the globs only collide under all-features tooling runs.
#![allow(ambiguous_glob_reexports)]

#[cfg(feature = "stm32h745i-disco")]
pub use board_stm32h745i_disco::*;

#[cfg(feature = "qemu-virt-aarch64")]
pub use board_qemu_virt_aarch64::*;

#[cfg(feature = "qemu-virt-riscv64")]
pub use board_qemu_virt_riscv64::*;

#[cfg(feature = "xmc4700-relax")]
pub use board_xmc4700_relax::*;
