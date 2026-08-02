//! Board support for the XpressReal T3 (Realtek RTD1619B, 4× Cortex-A55).
//!
//! Peripheral syscons sit on rbus at `0x9800_0000`, so a device-tree node
//! `syscon@1d000` is `0x9801_d000` here.

#![no_std]

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_drivers::rtd16xx::board_devices::{gpio_pin, Button, Led};
use thyra_hal::dt::{button, led, CpuNode, MemKind, MemNode, MmioNode, UartNode};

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

/// ISO GPIO — 82 pins in three banks of 32, at `iso + 0x100`.
pub const GPIO: MmioNode = MmioNode { base: 0x9800_7100, irq: None, clock_hz: 0 };

// Devices are named by their SILKSCREEN label, not by colour.

/// User LEDs, in silkscreen order: LED1 is the device tree's `pwr-led`
/// (GPIO 62), LED2 its `ssd-led` (GPIO 47).
///
/// LED2 is active-low, verified on the board. The device tree marks both
/// `GPIO_ACTIVE_HIGH`, which describes the `SSD_LED` net; that net drives
/// the LED through an inverting transistor stage (Q4).
pub const LED_NAMES: [&str; 2] = ["LED1", "LED2"];
pub const LED_NODES: [thyra_hal::dt::LedNode; 2] =
    [led(gpio_pin(62)), led(gpio_pin(47)).active_low()];

/// The board's single user button, silkscreen `Install/User_KEY`, on
/// GPIO 26.
///
/// Pressed-low, verified on the board: the pin is biased high (the device
/// tree's `bias-pull-up`) and the switch pulls it to ground.
pub const BUTTON_NAMES: [&str; 1] = ["User_KEY"];
pub const BUTTON_NODES: [thyra_hal::dt::ButtonNode; 1] = [button(gpio_pin(26)).active_low()];

static LEDS_TAKEN: AtomicU32 = AtomicU32::new(0);
static BUTTONS_TAKEN: AtomicU32 = AtomicU32::new(0);

fn claim(taken: &AtomicU32, i: usize, count: usize) -> bool {
    i < count && taken.fetch_or(1 << i, Ordering::AcqRel) & (1 << i) == 0
}

/// Claim the LED at silkscreen index `i` ([`LED_NAMES`]); `None` if it
/// does not exist or is already owned.
pub fn take_led(i: usize) -> Option<Led> {
    claim(&LEDS_TAKEN, i, LED_NAMES.len()).then(|| Led::bind(LED_NODES[i]))
}

/// Claim the button at silkscreen index `i` ([`BUTTON_NAMES`]).
pub fn take_button(i: usize) -> Option<Button> {
    claim(&BUTTONS_TAKEN, i, BUTTON_NAMES.len()).then(|| Button::bind(BUTTON_NODES[i]))
}

/// Cores, for `lscore`. The clock is declared, not measured: the PMU
/// cycle counter reads 0 on this part.
pub const CPUS: [CpuNode; 4] = [
    CpuNode { name: "A55-0", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 0 },
    CpuNode { name: "A55-1", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 1 },
    CpuNode { name: "A55-2", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 2 },
    CpuNode { name: "A55-3", arch: "armv8-a", mhz: 1500, cluster: Some(0), id: 3 },
];

/// DRAM banks the bootloader leaves available, from U-Boot `bdinfo`.
/// The part is 2 GiB LPDDR4 in two channels running at different rates
/// (2666 and 3201 MT/s); the banks are carved out of a ~4 GiB address
/// space, so `bdinfo` calls the total "effective". Channel-to-bank
/// attribution is not exposed, hence one rate string for all.
pub const MEMORIES: [MemNode; 6] = [
    dram("DRAM0", 0x0004_0000, 0x7ffc_0000),
    dram("DRAM1", 0x8002_0000, 0x080e_0000),
    dram("DRAM2", 0x8a10_0000, 0x0def_c000),
    dram("DRAM3", 0x9820_0000, 0x00df_0000),
    dram("DRAM4", 0x9900_0000, 0x0700_0000),
    dram("DRAM5", 0xa020_0000, 0x5ee0_0000),
];

const fn dram(name: &'static str, base: usize, len: usize) -> MemNode {
    MemNode { name, kind: MemKind::Dram, base, len, speed: "LPDDR4-2666/3201" }
}

/// Chainload entry point. Must stay clear of U-Boot's relocation at
/// `0x03f6_0000` and its stack/FDT/page tables from `0x7f13_xxxx` up.
pub const LOAD_ADDR: usize = 0x1000_0000;
