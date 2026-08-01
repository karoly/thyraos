//! Device tree for the QEMU `virt` machine, aarch64 flavor.
//!
//! Fixed in practice; once the runtime FDT parser lands these become the
//! fallback the parser verifies against.

#![no_std]

use thyra_hal::dt::{MmioNode, UartNode};

/// PL011, pre-initialized by QEMU (clock_hz informational).
pub const CONSOLE: UartNode = UartNode {
    mmio: MmioNode { base: 0x0900_0000, irq: Some(33), clock_hz: 24_000_000 },
    reg_shift: 0,
};

/// GICv2 distributor / CPU interface.
pub const GICD: MmioNode = MmioNode { base: 0x0800_0000, irq: None, clock_hz: 0 };
pub const GICC: MmioNode = MmioNode { base: 0x0801_0000, irq: None, clock_hz: 0 };
