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

use thyra_hal::dt::{MmioNode, UartNode};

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

/// Platform-Level Interrupt Controller (external interrupts).
pub const PLIC: MmioNode = MmioNode { base: 0x7000_0000, irq: None, clock_hz: 0 };
/// Core-Local Interruptor (software + timer interrupts).
pub const CLINT: MmioNode = MmioNode { base: 0x7400_0000, irq: None, clock_hz: 0 };

/// Where U-Boot loads and enters our image (OpenSBI owns the first 2 MiB
/// of DRAM, exactly like QEMU virt).
pub const LOAD_ADDR: usize = 0x8020_0000;
