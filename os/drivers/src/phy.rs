//! Ethernet PHY management over any [`thyra_hal::MdioBus`]: the
//! clause-22 register set is IEEE 802.3, identical whatever chip the
//! board mounts and whatever SoC drives the bus, so it lives here
//! with the other board-level silicon (like the FT5336), not under an
//! MCU family. Which address the PHY answers on is board wiring: the
//! board tree's business.

use thyra_hal::MdioBus;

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

/// Find a PHY: the hinted address first (the board tree's word), then
/// a full scan. An empty address floats the bus to 0xFFFF; a real PHY
/// drives its id.
pub fn find(bus: &mut impl MdioBus, hint: u8) -> Option<u8> {
    for addr in core::iter::once(hint).chain(0..32u8) {
        match bus.read(addr, PHYID1) {
            Some(0xFFFF) | Some(0x0000) | None => {}
            Some(_) => return Some(addr),
        }
    }
    None
}

/// The identifier registers, as (id1, id2).
pub fn id(bus: &mut impl MdioBus, addr: u8) -> (u16, u16) {
    (
        bus.read(addr, PHYID1).unwrap_or(0),
        bus.read(addr, PHYID2).unwrap_or(0),
    )
}

/// Chip name for a known id (OUI + model, revision masked off).
pub fn known_name(id1: u16, id2: u16) -> &'static str {
    match ((id1 as u32) << 16 | id2 as u32) & 0xFFFF_FFF0 {
        0x0007_C110 => " (LAN8740A)",
        0x0007_C120 => " (LAN8741A)",  // MEASURED on the FRDM-MCXN947
        0x0007_C130 => " (LAN8742A)",
        0x2000_5C90 => " (DP83848)",
        0x004D_D070 => " (AR8035)",
        0x004D_D080 => " (AR8031)",
        _ => "",
    }
}

/// One BMSR read. The link bit latches low across drops; read twice
/// when "now" matters more than "since last look".
pub fn bmsr(bus: &mut impl MdioBus, addr: u8) -> u16 {
    bus.read(addr, BMSR).unwrap_or(0)
}

/// The 1000BASE-T registers. Only a gigabit chip implements them, and
/// a chip that does not returns zero, which reads as "no gigabit
/// ability" and needs no special case.
pub const CTRL1000: u8 = 9;
pub const STAT1000: u8 = 10;

/// What a link settled on. A controller cannot see this for itself and
/// has to be told, which is the whole reason for reading it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Speed {
    M10,
    M100,
    M1000,
}

impl Speed {
    pub fn as_str(self) -> &'static str {
        match self {
            Speed::M10 => "10",
            Speed::M100 => "100",
            Speed::M1000 => "1000",
        }
    }
}

/// What both ends agreed on, gigabit included.
///
/// The arbitration order is the standard's: the fastest ability both
/// ends advertise wins, and full duplex beats half at the same speed.
/// The gigabit advertisement lives in its own pair of registers, where
/// this side's is in `CTRL1000` and the other side's in `STAT1000`, and
/// the two are shifted differently, which is why they are masked apart
/// rather than intersected like the rest.
pub fn negotiated_gbit(bus: &mut impl MdioBus, addr: u8) -> (Speed, bool) {
    let mine = bus.read(addr, CTRL1000).unwrap_or(0);
    let theirs = bus.read(addr, STAT1000).unwrap_or(0);
    // Advertisement: bit 9 full, bit 8 half. Partner: bit 11 full,
    // bit 10 half.
    let gbit_full = mine & (1 << 9) != 0 && theirs & (1 << 11) != 0;
    let gbit_half = mine & (1 << 8) != 0 && theirs & (1 << 10) != 0;
    if gbit_full || gbit_half {
        return (Speed::M1000, gbit_full);
    }
    let (speed100, full_duplex) = negotiated(bus, addr);
    (if speed100 { Speed::M100 } else { Speed::M10 }, full_duplex)
}

/// What both ends agreed on, from the advertisement registers: the
/// highest common ability wins (802.3 arbitration order).
pub fn negotiated(bus: &mut impl MdioBus, addr: u8) -> (bool, bool) {
    let common = bus.read(addr, ANAR).unwrap_or(0) & bus.read(addr, ANLPAR).unwrap_or(0);
    let speed100 = common & (3 << 7) != 0;
    let full_duplex =
        common & (1 << 8) != 0 || (common & (3 << 7) == 0 && common & (1 << 6) != 0);
    (speed100, full_duplex)
}
