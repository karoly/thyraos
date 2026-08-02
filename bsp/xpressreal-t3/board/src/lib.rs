//! Board support for the XpressReal T3 (Realtek RTD1619B, Cortex-A55).
//!
//! The RTD1619B has **no public TRM**, so every fact here comes from the
//! Realtek vendor device tree rather than a datasheet — and specifically
//! from `rtd16xx.dtsi`, which describes the **RTD1619**, not the B
//! variant (mainline carries no `rtd1619b.dtsi`). The families are close,
//! but that makes these addresses *inferred*, not established.
//!
//! Everything below is therefore marked VERIFY until checked against the
//! board itself from the U-Boot prompt (`md` the UART, `bdinfo` for DRAM)
//! — the same way the Pico-Pi's console was pinned down.

#![no_std]

use thyra_hal::dt::{CpuNode, MemNode, MmioNode, UartNode};

/// UART0 → 40-pin header pin 8 (TX) / pin 10 (RX), pin 6 GND, 3.3 V,
/// **460800 8N1** — note the rate differs from every other board here.
///
/// Address is the rbus base (`0x9800_0000`) + the `iso` syscon
/// (`0x7000`) + `serial@800`. Synopsys DW 16550 with 32-bit register
/// spacing, so `thyra_drivers::uart16550` drives it with `reg_shift = 2`.
/// VERIFY on hardware.
pub const CONSOLE: UartNode = UartNode {
    mmio: MmioNode { base: 0x9800_7800, irq: Some(68), clock_hz: 27_000_000 },
    reg_shift: 2,
};

/// GIC**v3** — distributor, then the redistributor region (0xc0000 spans
/// one 128 KB frame pair per core). This is the reason the T3 needs a new
/// interrupt-controller driver: `drivers/gicv2.rs` cannot drive it, since
/// v3 puts the CPU interface in system registers (`ICC_*_EL1`) and gates
/// each core behind its own redistributor. VERIFY.
pub const GICD: MmioNode = MmioNode { base: 0xFF10_0000, irq: None, clock_hz: 0 };
pub const GICR: MmioNode = MmioNode { base: 0xFF14_0000, irq: None, clock_hz: 0 };

/// SCPU wrapper syscon (`syscon@1d000` on rbus `0x9800_0000`). The
/// thermal sensor lives inside it, and so does the "sensor latch" the
/// driver has to release.
pub const SCPU_WRAPPER: MmioNode = MmioNode { base: 0x9801_D000, irq: None, clock_hz: 0 };

/// Die temperature sensor — `thermal-sensor@b00` within the SCPU
/// wrapper, i.e. `0x9801_db00`, per the RTD1619B device tree
/// (`realtek,rtd1619b-thermal-sensor`).
pub const THERMAL: MmioNode = MmioNode { base: 0x9801_DB00, irq: None, clock_hz: 0 };

/// Cores of the SoC, for `lscore`. 1500 MHz is what U-Boot's `bdinfo`
/// reports on this board ("ARM frequency = 1500 MHz"); it is declared
/// rather than measured because the PMU cycle counter reads 0 here.
pub const CPUS: [CpuNode; 4] = [
    CpuNode { name: "A55-0", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 0 },
    CpuNode { name: "A55-1", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 1 },
    CpuNode { name: "A55-2", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 2 },
    CpuNode { name: "A55-3", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 3 },
];

/// Memory map for `lsmem`. DRAM base and size are deliberately absent
/// until `bdinfo` reports them at the U-Boot prompt: the vendor DTSI
/// carries no memory node (it lives in the board `.dts`), and inventing
/// one is exactly the habit this project avoids.
pub const MEMORIES: [MemNode; 0] = [];

/// Placeholder for the chainload entry point. VERIFY against `bdinfo`
/// before use — it must clear both U-Boot's own relocation and the low
/// DRAM it uses for scratch, as on the Pico-Pi.
pub const LOAD_ADDR: usize = 0;

/// The T3's PSCI conduit is `smc` (vendor DT, `arm,psci-1.0`), which is
/// what `thyra_arch_aarch64::reboot` falls back to after trying HVC, and
/// what secondary-core bring-up will use when SMP lands.
pub const PSCI_USES_SMC: bool = true;
