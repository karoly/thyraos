//! Ethernet (ENET) on the MCX N: this part's clocks and reset over the
//! shared Synopsys EQOS driver in [`crate::dwmac`], which is the same
//! IP ST ships as ETH on the STM32H7.
//!
//! Two things differ from that part and both make this one simpler.
//! The Cortex-M33 here has no data cache, so the DMA sees the core's
//! stores without maintenance and the driver is handed
//! [`dwmac::COHERENT`]. And the RMII reference clock comes from the
//! PHY into `ENET0_TX_CLK` rather than from the SoC, so the internal
//! selector is set to no clock, which is what NXP's own example does
//! (`kNONE_to_ENETRMII`).
//!
//! One trap, and it costs nothing once known: `ENET_PHY_INTF_SEL`
//! resets to MII. Until it is set to RMII the MAC has no receive
//! clock, and the way that shows is misleading, because everything
//! before it works: the station-management bus reads the PHY, the PHY
//! negotiates a link with the cable, and only then does the DMA's
//! soft reset hang, since that reset is clocked by the interface.
//!
//! Pads are the board's business, as everywhere else: the tree names
//! the nine RMII pins and the board file routes them.

use super::syscon;
use crate::dwmac;

pub use crate::dwmac::{Eth, Mdio, RAM_CLAIM};

/// ENET0, the non-secure alias, as the rest of this port uses.
const ENET_BASE: usize = 0x4010_0000;

/// CSR clock range 150..250 MHz: MDC is the CSR clock over 102, about
/// 1.5 MHz at this part's 150 MHz, inside the IEEE 2.5 MHz ceiling.
const CR_DIV102: u32 = 0b0100 << 8;

/// Clock the block, pulse its reset, and hand back the
/// station-management bus.
///
/// The reset pulse is NXP's order: gate on first, then assert and
/// release, so the block comes out of reset already clocked.
pub fn mdio() -> Mdio {
    // RMII, not the MII this resets to, and no internal reference
    // clock: the PHY drives one in. Both before the block is clocked.
    syscon::enet_rmii_mode();
    syscon::enet_rmii_clock_external();
    syscon::enable(syscon::ENET);
    syscon::hold_in_reset(syscon::ENET);
    syscon::enable(syscon::ENET);
    // SAFETY: the block is clocked and out of reset above.
    unsafe { Mdio::new(ENET_BASE, CR_DIV102) }
}

/// Full MAC and DMA bring-up on this part's block.
pub fn up(
    ram: &thyra_hal::dt::MemRegion,
    mac: &[u8; 6],
    speed100: bool,
    full_duplex: bool,
) -> Option<Eth> {
    // SAFETY: the base is this part's ENET0, clocked by `mdio` above,
    // and the RAM is the region the board tree set aside for it. The
    // M33 has no data cache, so the DMA needs no maintenance.
    unsafe { Eth::up(ENET_BASE, dwmac::COHERENT, ram, mac, speed100, full_duplex) }
}
