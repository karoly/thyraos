//! Ethernet MAC (ETH1) on the STM32H7: this part's clocks, its cache
//! maintenance and its unique id, over the shared Synopsys EQOS driver
//! in [`crate::dwmac`], which is the same IP NXP ships as ENET.
//!
//! Memory: the ETH DMA cannot reach the M7's DTCM (where this image's
//! data lives), so rings and buffers live in the DMA-reachable region
//! the board tree dedicates to ethernet (the `ETH_SRAM` export, a
//! slice of AXI SRAM on the DISCO), handed to [`Eth::up`] as data.
//! The M7 D-cache is on and no MPU region is spare (0 is SRAM3, 1..15
//! are stack guards), so coherence is explicit and passed to the
//! shared driver as the two operations below.

use core::ptr::{read_volatile, write_volatile};

use super::rcc;
use crate::dwmac;

pub use crate::dwmac::{Eth, Mdio, RAM_CLAIM};

const ETH_BASE: usize = 0x4002_8000;

/// CSR clock range 150..250 MHz: MDC = HCLK/102, about 2 MHz at our
/// 200 MHz AHB, inside the IEEE 2.5 MHz ceiling.
const CR_DIV102: u32 = 0b0100 << 8;

const DCIMVAC: usize = 0xE000_EF5C; // d-cache invalidate by address
const DCCMVAC: usize = 0xE000_EF68; // d-cache clean by address

fn cache_op(op: usize, addr: usize, len: usize) {
    // The barriers are cfg-gated (the dma.rs pattern) because this
    // file compiles for every target in the workspace and ARM barrier
    // mnemonics do not assemble elsewhere; the M7 the code actually
    // runs on always takes the gated path.
    #[cfg(target_arch = "arm")]
    macro_rules! barrier {
        ($($i:literal),*) => { unsafe { core::arch::asm!($($i),*) } };
    }
    #[cfg(not(target_arch = "arm"))]
    macro_rules! barrier {
        ($($i:literal),*) => {};
    }
    let mut line = addr & !31;
    barrier!("dsb");
    unsafe {
        while line < addr + len {
            write_volatile(op as *mut u32, line as u32);
            line += 32;
        }
    }
    barrier!("dsb", "isb");
}

fn clean(addr: usize, len: usize) {
    cache_op(DCCMVAC, addr, len);
}

fn invalidate(addr: usize, len: usize) {
    cache_op(DCIMVAC, addr, len);
}

/// This core has a data cache the DMA does not see into.
const COHERENCE: dwmac::Coherence =
    dwmac::Coherence { clean: Some(clean), invalidate: Some(invalidate) };

/// Enable the MAC's bus clocks and hand back the station-management
/// bus. The caller routes MDIO and MDC to the pads first (board
/// wiring, not the chip's business).
pub fn mdio() -> Mdio {
    rcc::enable(rcc::AHB1ENR, 15); // ETH1MACEN
    rcc::enable(rcc::AHB1ENR, 16); // ETH1TXEN
    rcc::enable(rcc::AHB1ENR, 17); // ETH1RXEN
    // SAFETY: the block's clocks are on the three lines above.
    unsafe { Mdio::new(ETH_BASE, CR_DIV102) }
}

/// Full MAC and DMA bring-up on this part's block.
pub fn up(
    ram: &thyra_hal::dt::MemRegion,
    mac: &[u8; 6],
    speed100: bool,
    full_duplex: bool,
) -> Option<Eth> {
    // SAFETY: the base is this part's ETH1, clocked by `mdio` above,
    // and the RAM is the region the board tree set aside for it.
    unsafe { Eth::up(ETH_BASE, COHERENCE, ram, mac, speed100, full_duplex) }
}

/// A locally-administered MAC address seeded from the die's unique id
/// (UID at 0x1FF1_E800, RM0399): stable per board, colliding with
/// nothing manufactured.
pub fn board_mac() -> [u8; 6] {
    let uid = unsafe {
        [
            read_volatile(0x1FF1_E800usize as *const u32),
            read_volatile(0x1FF1_E804usize as *const u32),
            read_volatile(0x1FF1_E808usize as *const u32),
        ]
    };
    let h = uid[0] ^ uid[1].rotate_left(11) ^ uid[2].rotate_left(22);
    [
        0x02, // locally administered, unicast
        0x7A, // "z" for ThyraOS
        (h >> 24) as u8,
        (h >> 16) as u8,
        (h >> 8) as u8,
        h as u8,
    ]
}
