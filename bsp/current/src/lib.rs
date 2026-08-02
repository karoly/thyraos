//! The board this image is being built for — a facade the platform crate
//! selects via a cargo feature, so examples and libraries write
//! `use board_current as board;` and never name a concrete board.
//!
//! **Board contract**: for the shared examples to compile, a board
//! re-exported here provides (as applicable):
//!
//! - `CONSOLE`, `CONSOLE_TX`, `CONSOLE_RX` — console UART node and pins
//! - `LED_NAMES`, `LED_NODES`, `take_led(i)` — user LEDs, indexed in
//!   **silkscreen order** and named by their printed label (`"LD6"`,
//!   `"LED1"`), never by colour: the label is the only thing a user can
//!   match against the board in front of them
//! - `BUTTON_NAMES`, `BUTTON_NODES`, `take_button(i)` — same for buttons
//! - `SHARED_SRAM`, `LOG_RING_OFF`, `APP_IPC_OFF` — AMP targets only
//!
//! Boards without a device simply omit it; consumers gate on what they
//! use. `take_*` are singletons: a second claim returns `None`.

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

#[cfg(feature = "milkv-duos")]
pub use board_milkv_duos::*;

#[cfg(feature = "xpressreal-t3")]
pub use board_xpressreal_t3::*;

#[cfg(feature = "pico-pi-imx7")]
pub use board_pico_pi_imx7::*;
