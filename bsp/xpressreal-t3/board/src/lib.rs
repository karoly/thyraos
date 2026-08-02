//! Board support for the XpressReal T3 (Realtek RTD1619B, 4× Cortex-A55).
//!
//! Peripheral syscons sit on rbus at `0x9800_0000`, so a device-tree node
//! `syscon@1d000` is `0x9801_d000` here.

#![no_std]

use thyra_hal::dt::{CpuNode, MemNode, MmioNode, UartNode};

/// UART0 — 40-pin header pin 8 (TX), pin 10 (RX), pin 6 (GND), 3.3 V,
/// **460800 8N1**. Synopsys DW 16550, 32-bit register spacing.
pub const CONSOLE: UartNode = UartNode {
    mmio: MmioNode { base: 0x9800_7800, irq: Some(68), clock_hz: 27_000_000 },
    reg_shift: 2,
};

/// GICv3 distributor, and the redistributor region: one 128 KiB frame
/// pair per core, so core N is at `GICR.base + N * 0x2_0000`.
pub const GICD: MmioNode = MmioNode { base: 0xFF10_0000, irq: None, clock_hz: 0 };
pub const GICR: MmioNode = MmioNode { base: 0xFF14_0000, irq: None, clock_hz: 0 };

/// SCPU wrapper syscon. Contains the thermal sensor at `+0xb00` and its
/// status latch at `+0x604`.
pub const SCPU_WRAPPER: MmioNode = MmioNode { base: 0x9801_D000, irq: None, clock_hz: 0 };

/// Die temperature sensor, `SCPU_WRAPPER + 0xb00`.
pub const THERMAL: MmioNode = MmioNode { base: 0x9801_DB00, irq: None, clock_hz: 0 };

/// Cores, for `lscore`. The clock is declared, not measured: the PMU
/// cycle counter reads 0 on this part.
pub const CPUS: [CpuNode; 4] = [
    CpuNode { name: "A55-0", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 0 },
    CpuNode { name: "A55-1", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 1 },
    CpuNode { name: "A55-2", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 2 },
    CpuNode { name: "A55-3", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 3 },
];

/// Memory map for `lsmem`. TODO: six DRAM banks per `bdinfo`; bank 0 is
/// `0x0004_0000`..`0x7fff_ffff`.
pub const MEMORIES: [MemNode; 0] = [];

/// Chainload entry point. Must stay clear of U-Boot's relocation at
/// `0x03f6_0000` and its stack/FDT/page tables from `0x7f13_xxxx` up.
pub const LOAD_ADDR: usize = 0x1000_0000;
