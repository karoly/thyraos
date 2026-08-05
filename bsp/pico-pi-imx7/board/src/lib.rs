//! Board support for the TechNexion Pico-Pi i.MX7D.
//!
//! The wiring lives in `../board.dts` as data, compiled at build time
//! by `thyra-dtc` into the consts this crate exports (console, GIC,
//! watchdog, cores including the M4, memory map, and the DDR layout
//! the A7/M4 pair shares). A typo in the tree fails the build, never
//! the boot. Everything this board needs beyond its facts lives in
//! shared crates (the non-coherent console ring is `drivers::ncring`),
//! so this file is the generated consts plus the tree itself.

#![no_std]

include!(concat!(env!("OUT_DIR"), "/board_dt.rs"));

/// The same tree as a flattened device tree blob: platforms hand its
/// address to the kernel as `BootInfo::dtb` for the `/dt` namespace.
pub const DTB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/board.dtb"));
