//! Board support for the STM32H745I-DISCO (UM2488, MB1381).
//!
//! Everything lives in `../board.dts` as data, compiled at build time
//! by `thyra-dtc`: device-tree nodes, pin references, the core and
//! memory tables, and (because the tree names its driver family) the
//! owned-device layer too: `take_led`/`take_button` enforce single
//! ownership, generated with the same semantics on every board. A typo
//! in the tree fails the build, never the boot. Nothing here is
//! hand-written but this doc.

#![no_std]

include!(concat!(env!("OUT_DIR"), "/board_dt.rs"));

/// The same tree as a flattened device tree blob, compiled from
/// board.dts alongside the consts above. Platforms hand its address to
/// the kernel as `BootInfo::dtb`, so `dt` and the `/dt` namespace show
/// this board exactly the way a firmware-passed tree would.
pub const DTB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/board.dtb"));
