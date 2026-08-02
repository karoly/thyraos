//! Board support for the TechNexion Pico-Pi i.MX7D.
//!
//! NXP i.MX 7Dual: 2× Cortex-A7 @ 792 MHz + 1× Cortex-M4. This crate
//! describes the A7 view; the M4 port (started by U-Boot's `bootaux`)
//! will reuse it.
//!
//! Verified on hardware: U-Boot 2015.04 reports 512 MiB at 0x8000_0000
//! and relocates itself to ~0x9FF6_A000, and Linux names the console
//! `/dev/ttymxc4` — the fifth UART.

#![no_std]

use thyra_hal::dt::{MemRegion, MmioNode, UartNode};

/// UART5 → the on-board FT232R on the micro-USB debug port, 115200 8N1.
/// The bootloader leaves it configured, so the driver only moves bytes.
pub const CONSOLE: UartNode = UartNode {
    mmio: MmioNode { base: 0x30A7_0000, irq: Some(48), clock_hz: 24_000_000 },
    reg_shift: 0,
};

/// GIC-400: distributor and CPU interface.
pub const GICD: MmioNode = MmioNode { base: 0x3100_1000, irq: None, clock_hz: 0 };
pub const GICC: MmioNode = MmioNode { base: 0x3100_2000, irq: None, clock_hz: 0 };

/// DDR3L, as reported by U-Boot's `bdinfo`.
pub const DRAM: MemRegion = MemRegion { base: 0x8000_0000, len: 0x2000_0000 };

/// Where U-Boot loads and enters our image: clear of its own relocation
/// (0x9FF6_0000 and up) and of the low DDR U-Boot uses for scratch.
pub const LOAD_ADDR: usize = 0x8080_0000;
