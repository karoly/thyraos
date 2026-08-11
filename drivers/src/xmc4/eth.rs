//! Ethernet MAC (ETH0): MDIO station management plus polled frame
//! TX/RX over the descriptor DMA. This is the older Synopsys MAC
//! generation (MAC registers at 0x5000_C000, DMA at +0x1000), not the
//! EQOS the STM32H7 carries: descriptors are chained through their
//! second buffer pointer and the doorbells are the poll-demand
//! registers, so almost nothing beyond the concept is shared with
//! that driver. Offsets and bit positions per the XMC4700 CMSIS
//! header; the bring-up order follows Infineon's xmc_eth_mac.c.
//!
//! Memory: rings and buffers live in the DMA-reachable region the
//! board tree dedicates to ethernet ([`Eth::up`]'s `ram`; DSRAM2 on
//! the Relax Kit, the block the manual sets aside for communication
//! masters). The M4 has no data cache, so unlike the H7 driver there
//! is no coherence choreography here at all.
//!
//! Chip-level routing: the RX/MDIO input paths go through the SCU's
//! ETH0_CON multiplexer ([`rmii_route`]); which option each signal
//! uses is board wiring, so the selects come from the board tree.

use core::ptr::{read_volatile, write_volatile};

const ETH_BASE: usize = 0x5000_C000;
const MAC_CONFIGURATION: usize = ETH_BASE + 0x0000;
const MAC_FRAME_FILTER: usize = ETH_BASE + 0x0004;
const GMII_ADDRESS: usize = ETH_BASE + 0x0010;
const GMII_DATA: usize = ETH_BASE + 0x0014;
const FLOW_CONTROL: usize = ETH_BASE + 0x0018;
const MAC_ADDRESS0_HIGH: usize = ETH_BASE + 0x0040;
const MAC_ADDRESS0_LOW: usize = ETH_BASE + 0x0044;
const BUS_MODE: usize = ETH_BASE + 0x1000;
const TRANSMIT_POLL_DEMAND: usize = ETH_BASE + 0x1004;
const RECEIVE_POLL_DEMAND: usize = ETH_BASE + 0x1008;
const RECEIVE_LIST_ADDRESS: usize = ETH_BASE + 0x100C;
const TRANSMIT_LIST_ADDRESS: usize = ETH_BASE + 0x1010;
const STATUS: usize = ETH_BASE + 0x1014;
const OPERATION_MODE: usize = ETH_BASE + 0x1018;

// SCU side: clock domain, gate, reset (same trio the SDMMC needed),
// and the ETH0_CON input multiplexer.
const SCU_CLKSET: usize = 0x5000_4604;
const SCU_CGATCLR2: usize = 0x5000_4660;
const SCU_PRCLR2: usize = 0x5000_442C;
const CLKSET_ETH0CEN: u32 = 1 << 2;
const ETH0_BIT2: u32 = 1 << 2; // CGATCLR2 and PRCLR2 use the same position
const ETH0_CON: usize = 0x5000_4040;

const BUS_MODE_SWR: u32 = 1 << 0;
const BUS_MODE_PBL32: u32 = 0x20 << 8;
const BUS_MODE_FB: u32 = 1 << 16;
const BUS_MODE_AAL: u32 = 1 << 25;
const OP_SR: u32 = 1 << 1; // start receive
const OP_OSF: u32 = 1 << 2;
const OP_ST: u32 = 1 << 13; // start transmit
const OP_TSF: u32 = 1 << 21;
const OP_RSF: u32 = 1 << 25;
const CFG_RE: u32 = 1 << 2;
const CFG_TE: u32 = 1 << 3;
const CFG_DM: u32 = 1 << 11;
const CFG_FES: u32 = 1 << 14;
const FILTER_PR: u32 = 1 << 0;
const FLOW_DZPQ: u32 = 1 << 7;
const STATUS_TPS: u32 = 1 << 1; // write-1-clear
const STATUS_TU: u32 = 1 << 2;
const STATUS_RU: u32 = 1 << 7;

const MB: u32 = 1 << 0; // MII busy
const MW: u32 = 1 << 1; // MII write

/// Which chip-level option each ETH input signal is wired to (the
/// A/B/C/D columns of the ETH0_CON multiplexer); board-tree facts.
pub struct RmiiSources {
    pub rxd0: u8,
    pub rxd1: u8,
    pub rxer: u8,
    pub clk_rmii: u8,
    pub crs_dv: u8,
    pub mdio: u8,
}

/// Route the RX/MDIO inputs and select RMII mode (INFSEL). The pads
/// themselves (IOCR modes, PDISC on the analog port) are the board
/// glue's business; this is the mux behind them.
pub fn rmii_route(s: &RmiiSources) {
    let con = (s.rxd0 as u32)
        | (s.rxd1 as u32) << 2
        | (s.clk_rmii as u32) << 8
        | (s.crs_dv as u32) << 10
        | (s.rxer as u32) << 14
        | (s.mdio as u32) << 22
        | 1 << 26; // INFSEL: RMII
    unsafe { write_volatile(ETH0_CON as *mut u32, con) };
}

pub struct Mdio {
    /// GMII_ADDRESS CR field for the current fSYS, picked per the
    /// IEEE 2.5 MHz MDC ceiling (144 MHz / 62 = 2.3 MHz here).
    cr: u32,
}

impl Mdio {
    /// Ungate the ETH0 clocks and release its reset. `hz` is the
    /// system clock the MAC runs from, for the MDC divider.
    pub fn new(hz: u32) -> Mdio {
        unsafe {
            write_volatile(SCU_CLKSET as *mut u32, CLKSET_ETH0CEN);
            write_volatile(SCU_CGATCLR2 as *mut u32, ETH0_BIT2);
            write_volatile(SCU_PRCLR2 as *mut u32, ETH0_BIT2);
            let _ = read_volatile(SCU_CGATCLR2 as *const u32);
        }
        // Divider encodings per xmc_eth_mac.c (CR field, bits 5:2).
        let cr = match hz {
            ..=35_000_000 => 2,  // /16
            ..=60_000_000 => 3,  // /26
            ..=100_000_000 => 0, // /42
            ..=150_000_000 => 1, // /62
            ..=200_000_000 => 4, // /102
            _ => 5,              // /124
        };
        Mdio { cr: cr << 2 }
    }

    fn transact(&mut self, cmd: u32) -> Option<()> {
        unsafe {
            write_volatile(GMII_ADDRESS as *mut u32, cmd | self.cr | MB);
            // A clause-22 frame is 64 MDC cycles, ~28 us at 2.3 MHz;
            // the bound only exists so a dead MAC cannot hang the shell.
            for _ in 0..1_000_000 {
                if read_volatile(GMII_ADDRESS as *const u32) & MB == 0 {
                    return Some(());
                }
            }
        }
        None
    }

    /// Clause-22 register read; None if the MAC never clears busy.
    /// (An absent PHY still "answers": the bus floats to 0xFFFF.)
    pub fn read(&mut self, phy: u8, reg: u8) -> Option<u16> {
        self.transact(((phy as u32) << 11) | ((reg as u32) << 6))?;
        Some(unsafe { read_volatile(GMII_DATA as *const u32) } as u16)
    }

    pub fn write(&mut self, phy: u8, reg: u8, value: u16) -> Option<()> {
        unsafe { write_volatile(GMII_DATA as *mut u32, value as u32) };
        self.transact(((phy as u32) << 11) | ((reg as u32) << 6) | MW)
    }
}

impl thyra_hal::MdioBus for Mdio {
    fn read(&mut self, phy: u8, reg: u8) -> Option<u16> {
        Mdio::read(self, phy, reg)
    }
    fn write(&mut self, phy: u8, reg: u8, value: u16) -> Option<()> {
        Mdio::write(self, phy, reg, value)
    }
}

// ---- frame TX/RX over the descriptor DMA -------------------------------

// Plain 4-word descriptors in chained mode (buffer2 = next). The
// vendor driver runs the 8-word ATDS shape instead, but that only
// works with its checksum-offload/timestamp engines feeding the
// extra words: with both off, the RX DMA wedges in the
// "time-stamp write" state after the first frame and every later
// frame dies as an RX FIFO overflow (found on silicon: 50 frames
// received, 0 written back, missed-frame counter climbing).
const TDES0_OWN: u32 = 1 << 31;
const TDES0_LS: u32 = 1 << 29;
const TDES0_FS: u32 = 1 << 28;
const TDES0_TCH: u32 = 1 << 20;
const RDES0_OWN: u32 = 1 << 31;
const RDES0_FL: u32 = 0x3FFF; // frame length, at bit 16, includes FCS
const RDES0_ES: u32 = 1 << 15;
const RDES0_FS: u32 = 1 << 9;
const RDES0_LS: u32 = 1 << 8;
const RDES1_RCH: u32 = 1 << 14;

const TX_COUNT: usize = 8;
const RX_COUNT: usize = 8;
/// Descriptors are 16 architectural bytes; spaced out to 32 for
/// round addresses (chained mode never walks past word 3).
const DESC_STRIDE: usize = 32;
const BUF_LEN: usize = 1600; // max frame 1518, plus slack

/// Bytes the driver claims from the base of the RAM region the board
/// tree hands to [`Eth::up`] (descriptors, then buffers); the
/// platform owns everything above this offset.
pub const RAM_CLAIM: usize = 0x8000;

fn desc(base: usize, i: usize, word: usize) -> *mut u32 {
    (base + i * DESC_STRIDE + 4 * word) as *mut u32
}

/// The frame-level interface. One instance owns the rings; polled, no
/// interrupts: callers pump [`Eth::recv`] while they wait.
pub struct Eth {
    tx_next: usize,
    rx_next: usize,
    txd: usize,
    rxd: usize,
    txbuf: usize,
}

impl Eth {
    /// Full MAC + DMA bring-up; `ram` is the DMA-reachable region the
    /// board tree dedicates to ethernet (the driver claims its first
    /// [`RAM_CLAIM`] bytes). [`rmii_route`] and [`Mdio::new`] must
    /// have run first: the DMA reset needs the RMII clock reaching
    /// the MAC, hence the timeout when it does not.
    pub fn up(
        ram: &thyra_hal::dt::MemRegion,
        mac: &[u8; 6],
        speed100: bool,
        full_duplex: bool,
    ) -> Option<Eth> {
        if ram.len < RAM_CLAIM {
            return None;
        }
        let txd = ram.base;
        let rxd = ram.base + 0x200;
        let txbuf = ram.base + 0x1000;
        let rxbuf = txbuf + TX_COUNT * BUF_LEN;
        unsafe {
            write_volatile(BUS_MODE as *mut u32, read_volatile(BUS_MODE as *const u32) | BUS_MODE_SWR);
            let mut ok = false;
            for _ in 0..1_000_000 {
                if read_volatile(BUS_MODE as *const u32) & BUS_MODE_SWR == 0 {
                    ok = true;
                    break;
                }
            }
            if !ok {
                return None;
            }

            write_volatile(FLOW_CONTROL as *mut u32, FLOW_DZPQ);
            // Store-and-forward both ways, OSF as the vendor driver.
            write_volatile(OPERATION_MODE as *mut u32, OP_RSF | OP_TSF | OP_OSF);
            write_volatile(BUS_MODE as *mut u32, BUS_MODE_AAL | BUS_MODE_FB | BUS_MODE_PBL32);

            // Rings: TX idle (chained, buffers bound once), every RX
            // descriptor armed with its buffer.
            for i in 0..TX_COUNT {
                write_volatile(desc(txd, i, 0), TDES0_TCH);
                write_volatile(desc(txd, i, 1), 0);
                write_volatile(desc(txd, i, 2), (txbuf + i * BUF_LEN) as u32);
                write_volatile(desc(txd, i, 3), desc(txd, (i + 1) % TX_COUNT, 0) as u32);
            }
            for i in 0..RX_COUNT {
                write_volatile(desc(rxd, i, 0), RDES0_OWN);
                write_volatile(desc(rxd, i, 1), RDES1_RCH | BUF_LEN as u32);
                write_volatile(desc(rxd, i, 2), (rxbuf + i * BUF_LEN) as u32);
                write_volatile(desc(rxd, i, 3), desc(rxd, (i + 1) % RX_COUNT, 0) as u32);
            }
            write_volatile(TRANSMIT_LIST_ADDRESS as *mut u32, txd as u32);
            write_volatile(RECEIVE_LIST_ADDRESS as *mut u32, rxd as u32);

            // Clear any latched DMA status, then addresses + filter.
            write_volatile(STATUS as *mut u32, 0xFFFF_FFFF);
            write_volatile(
                MAC_ADDRESS0_HIGH as *mut u32,
                (mac[5] as u32) << 8 | mac[4] as u32,
            );
            write_volatile(
                MAC_ADDRESS0_LOW as *mut u32,
                (mac[3] as u32) << 24 | (mac[2] as u32) << 16 | (mac[1] as u32) << 8 | mac[0] as u32,
            );
            // Perfect filter on our address + broadcast (reset value).
            write_volatile(MAC_FRAME_FILTER as *mut u32, 0);

            let mut cfg = CFG_RE | CFG_TE;
            if speed100 {
                cfg |= CFG_FES;
            }
            if full_duplex {
                cfg |= CFG_DM;
            }
            write_volatile(MAC_CONFIGURATION as *mut u32, cfg);
            write_volatile(
                OPERATION_MODE as *mut u32,
                read_volatile(OPERATION_MODE as *const u32) | OP_ST | OP_SR,
            );
        }
        Some(Eth { tx_next: 0, rx_next: 0, txd, rxd, txbuf })
    }

    /// All-frames mode for sniffing; normal mode filters to our
    /// unicast address plus broadcast.
    pub fn set_promiscuous(&mut self, on: bool) {
        unsafe { write_volatile(MAC_FRAME_FILTER as *mut u32, if on { FILTER_PR } else { 0 }) };
    }

    /// Queue one frame (without FCS; the MAC appends it). Returns
    /// false if the ring is full or the frame does not fit a buffer.
    pub fn send(&mut self, frame: &[u8]) -> bool {
        if frame.len() > BUF_LEN {
            return false;
        }
        let i = self.tx_next;
        if unsafe { read_volatile(desc(self.txd, i, 0)) } & TDES0_OWN != 0 {
            // Ring full; nudge a possibly-suspended engine so the
            // caller's retry finds room.
            unsafe {
                write_volatile(STATUS as *mut u32, STATUS_TU);
                write_volatile(TRANSMIT_POLL_DEMAND as *mut u32, 0);
            }
            return false;
        }
        let buf = self.txbuf + i * BUF_LEN;
        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf as *mut u8, frame.len());
            write_volatile(desc(self.txd, i, 1), frame.len() as u32 & 0x1FFF);
            write_volatile(desc(self.txd, i, 0), TDES0_OWN | TDES0_FS | TDES0_LS | TDES0_TCH);
            // Doorbell: clear a stopped-state flag, then poll-demand.
            write_volatile(STATUS as *mut u32, STATUS_TPS | STATUS_TU);
            write_volatile(TRANSMIT_POLL_DEMAND as *mut u32, 0);
        }
        self.tx_next = (i + 1) % TX_COUNT;
        true
    }

    /// Take the next received frame, FCS stripped off the length.
    /// None when the ring is empty; errored frames are dropped
    /// silently and the slot re-armed.
    pub fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            let i = self.rx_next;
            let rdes0 = unsafe { read_volatile(desc(self.rxd, i, 0)) };
            if rdes0 & RDES0_OWN != 0 {
                return None;
            }
            let buf = unsafe { read_volatile(desc(self.rxd, i, 2)) } as usize;
            let mut got = None;
            // Split frames and error summaries just recycle the slot.
            if rdes0 & RDES0_FS != 0 && rdes0 & RDES0_LS != 0 && rdes0 & RDES0_ES == 0 {
                let fl = (rdes0 >> 16 & RDES0_FL) as usize;
                let len = fl.saturating_sub(4).min(out.len());
                unsafe { core::ptr::copy_nonoverlapping(buf as *const u8, out.as_mut_ptr(), len) };
                got = Some(len);
            }
            unsafe {
                write_volatile(desc(self.rxd, i, 0), RDES0_OWN);
                // If the engine suspended on an all-owned ring, the
                // freshly re-armed slot plus a poll-demand resumes it.
                write_volatile(STATUS as *mut u32, STATUS_RU);
                write_volatile(RECEIVE_POLL_DEMAND as *mut u32, 0);
            }
            self.rx_next = (i + 1) % RX_COUNT;
            if got.is_some() {
                return got;
            }
        }
    }
}

impl thyra_hal::EthDevice for Eth {
    fn send(&mut self, frame: &[u8]) -> bool {
        Eth::send(self, frame)
    }
    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        Eth::recv(self, out)
    }
}

/// A locally-administered MAC address. Unlike the H7 there is no
/// documented per-die unique id on this part (Zephyr resorts to a
/// random MAC here), so this is a constant: fine for one board on a
/// LAN, and the 0x02 bit keeps it out of every manufactured range.
pub fn board_mac() -> [u8; 6] {
    [0x02, 0x7A, 0xC4, 0x70, 0x0E, 0x01] // "z", "C4700E"-ish
}
