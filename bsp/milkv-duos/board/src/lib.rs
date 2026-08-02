//! Board support for the Milk-V Duo S (SOPHGO SG2000, T-Head C906).
//!
//! First RISC-V silicon target. The SoC boots ROM → `fip.bin` (OpenSBI)
//! → U-Boot, both in the 0x8000_0000 DRAM window, and hands control to a
//! supervisor-mode kernel — the same environment QEMU `virt` provides, so
//! the riscv64 arch crate is unchanged.
//!
//! Facts here are from the SG2000 device tree / TRM; anything not yet
//! exercised on hardware is marked VERIFY.

#![no_std]

use thyra_hal::dt::{CpuNode, MemKind, MemNode, MmioNode, UartNode};

/// UART0 → 40-pin header: pin 8 = TX, pin 10 = RX, pin 6 = GND, 3.3 V,
/// 115200 8N1. Synopsys DW 16550: 32-bit register spacing (`reg-shift = 2`).
pub const CONSOLE: UartNode = UartNode {
    mmio: MmioNode {
        base: 0x0414_0000,
        irq: Some(44), // PLIC source for UART0. VERIFY at bring-up.
        clock_hz: 25_000_000,
    },
    reg_shift: 2,
};

/// CLINT `mtime` rate — also the SBI timer's unit.
pub const TIMEBASE_HZ: u64 = 25_000_000;

/// Cores of the SG2000, for `lscore`. We run on the big C906; the little
/// C906L runs SOPHGO's CVIRTOS and the 8051 is the low-power domain, so
/// neither can be measured from here — only declared. The part can also
/// boot a Cortex-A53 *instead of* the big C906 (board boot switch), which
/// is why no A53 is listed: it is an alternative to entry 0, not a peer.
pub const CPUS: [CpuNode; 3] = [
    CpuNode { name: "C906", arch: "riscv64", mhz: 1000, cluster: Some(0), id: 0 },
    CpuNode { name: "C906L", arch: "riscv64", mhz: 700, cluster: None, id: 1 },
    CpuNode { name: "8051", arch: "mcs-51", mhz: 0, cluster: None, id: 2 },
];

/// Memory map for `lsmem`. Both DRAM facts are hardware-verified rather
/// than transcribed: the FSBL prints `DDR3-4G-BGA` (4 Gbit = 512 MB) and
/// `Data rate=1866` on this very board during DDR bring-up.
pub const MEMORIES: [MemNode; 1] = [MemNode {
    name: "DRAM",
    kind: MemKind::Dram,
    base: 0x8000_0000,
    len: 512 * 1024 * 1024,
    speed: "DDR3-1866",
}];

/// Platform-Level Interrupt Controller (external interrupts).
pub const PLIC: MmioNode = MmioNode { base: 0x7000_0000, irq: None, clock_hz: 0 };
/// Core-Local Interruptor (software + timer interrupts).
pub const CLINT: MmioNode = MmioNode { base: 0x7400_0000, irq: None, clock_hz: 0 };

/// Where U-Boot loads and enters our image (OpenSBI owns the first 2 MiB
/// of DRAM, exactly like QEMU virt).
pub const LOAD_ADDR: usize = 0x8020_0000;
