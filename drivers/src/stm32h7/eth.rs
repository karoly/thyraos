//! Ethernet MAC (ETH1): for now only the MDIO station-management
//! interface, enough to interrogate the board's PHY and prove a live
//! link. Registers per RM0399 (the Synopsys EQOS MAC at 0x4002_8000);
//! offsets and bit positions cross-checked against stm32h745xx.h
//! (MACMDIOAR at +0x200, MACMDIODR at +0x204).

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const ETH_BASE: usize = 0x4002_8000;
const MACMDIOAR: usize = ETH_BASE + 0x200;
const MACMDIODR: usize = ETH_BASE + 0x204;

const MB: u32 = 1 << 0; // MII busy
const MOC_WR: u32 = 0b01 << 2;
const MOC_RD: u32 = 0b11 << 2;
/// CSR clock range 150..250 MHz: MDC = HCLK/102, ~2 MHz at our 200 MHz
/// AHB, inside the IEEE 2.5 MHz ceiling.
const CR_DIV102: u32 = 0b0100 << 8;

/// Clause-22 management registers every PHY implements.
pub const BMCR: u8 = 0;
pub const BMSR: u8 = 1;
pub const PHYID1: u8 = 2;
pub const PHYID2: u8 = 3;
pub const ANAR: u8 = 4;
pub const ANLPAR: u8 = 5;

pub const BMSR_LINK: u16 = 1 << 2;
pub const BMSR_ANEG_DONE: u16 = 1 << 5;
pub const BMSR_REMOTE_FAULT: u16 = 1 << 4;

pub struct Mdio(());

impl Mdio {
    /// Enable the MAC's bus clocks. The caller routes MDIO/MDC to the
    /// pads first (board wiring, not the chip's business).
    pub fn new() -> Mdio {
        rcc::enable(rcc::AHB1ENR, 15); // ETH1MACEN
        rcc::enable(rcc::AHB1ENR, 16); // ETH1TXEN
        rcc::enable(rcc::AHB1ENR, 17); // ETH1RXEN
        Mdio(())
    }

    fn transact(&mut self, cmd: u32) -> Option<()> {
        unsafe {
            write_volatile(MACMDIOAR as *mut u32, cmd | MB);
            // A clause-22 frame is 64 MDC cycles, ~32 us at 2 MHz; the
            // bound only exists so a dead MAC cannot hang the shell.
            for _ in 0..1_000_000 {
                if read_volatile(MACMDIOAR as *const u32) & MB == 0 {
                    return Some(());
                }
            }
        }
        None
    }

    /// Clause-22 register read; None if the MAC never clears busy.
    /// (An absent PHY still "answers": the bus floats to 0xFFFF.)
    pub fn read(&mut self, phy: u8, reg: u8) -> Option<u16> {
        self.transact(((phy as u32) << 21) | ((reg as u32) << 16) | CR_DIV102 | MOC_RD)?;
        Some(unsafe { read_volatile(MACMDIODR as *const u32) } as u16)
    }

    pub fn write(&mut self, phy: u8, reg: u8, value: u16) -> Option<()> {
        unsafe { write_volatile(MACMDIODR as *mut u32, value as u32) };
        self.transact(((phy as u32) << 21) | ((reg as u32) << 16) | CR_DIV102 | MOC_WR)
    }
}

impl Default for Mdio {
    fn default() -> Self {
        Self::new()
    }
}
