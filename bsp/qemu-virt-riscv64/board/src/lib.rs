//! Device tree for the QEMU `virt` machine, riscv64 flavor.

#![no_std]

use thyra_hal::dt::{MmioNode, UartNode};

/// ns16550a, divisor pre-programmed by OpenSBI.
pub const CONSOLE: UartNode = UartNode {
    mmio: MmioNode { base: 0x1000_0000, irq: Some(10), clock_hz: 3_686_400 },
    reg_shift: 0,
};

/// `time` CSR rate (the DTB's `timebase-frequency`).
pub const TIMEBASE_HZ: u64 = 10_000_000;
