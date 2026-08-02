//! Device tree for the QEMU `virt` machine, aarch64 flavor.
//!
//! Fixed in practice; once the runtime FDT parser lands these become the
//! fallback the parser verifies against.

#![no_std]

use thyra_hal::dt::{CpuNode, MemKind, MemNode, MmioNode, UartNode};

/// PL011, pre-initialized by QEMU (clock_hz informational).
pub const CONSOLE: UartNode = UartNode {
    mmio: MmioNode { base: 0x0900_0000, irq: Some(33), clock_hz: 24_000_000 },
    reg_shift: 0,
};

/// GICv2 distributor / CPU interface.
pub const GICD: MmioNode = MmioNode { base: 0x0800_0000, irq: None, clock_hz: 0 };
pub const GICC: MmioNode = MmioNode { base: 0x0801_0000, irq: None, clock_hz: 0 };

/// One emulated core. `mhz: 0` because an emulated part has no fixed
/// nominal clock — `lscore` measures what it actually runs at.
pub const CPUS: [CpuNode; 1] = [CpuNode {
    name: "cpu0", arch: "armv8-a", mhz: 0, cluster: Some(0), id: 0,
}];

/// RAM as QEMU maps it for `virt`, sized by the `-m` we launch with.
pub const MEMORIES: [MemNode; 1] = [MemNode {
    name: "RAM",
    kind: MemKind::Dram,
    base: 0x4000_0000,
    len: 512 * 1024 * 1024,
    speed: "",
}];
