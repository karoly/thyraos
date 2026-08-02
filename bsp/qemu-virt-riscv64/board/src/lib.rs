//! Device tree for the QEMU `virt` machine, riscv64 flavor.

#![no_std]

use thyra_hal::dt::{CpuNode, MemKind, MemNode, MmioNode, UartNode};

/// ns16550a, divisor pre-programmed by OpenSBI.
pub const CONSOLE: UartNode = UartNode {
    mmio: MmioNode { base: 0x1000_0000, irq: Some(10), clock_hz: 3_686_400 },
    reg_shift: 0,
};

/// `time` CSR rate (the DTB's `timebase-frequency`).
pub const TIMEBASE_HZ: u64 = 10_000_000;

/// One emulated hart. `mhz: 0` because an emulated part has no fixed
/// nominal clock — `lscore` measures what it actually runs at.
pub const CPUS: [CpuNode; 1] = [CpuNode {
    name: "hart0", arch: "riscv64", mhz: 0, cluster: Some(0), id: 0,
}];

/// RAM as QEMU maps it for `virt`, sized by the `-m` we launch with.
pub const MEMORIES: [MemNode; 1] = [MemNode {
    name: "RAM",
    kind: MemKind::Dram,
    base: 0x8000_0000,
    len: 512 * 1024 * 1024,
    speed: "",
}];
