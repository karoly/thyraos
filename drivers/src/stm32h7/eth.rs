//! Ethernet MAC (ETH1): the MDIO station-management interface plus a
//! polled frame TX/RX path over the MAC's descriptor DMA. Registers
//! per RM0399 (the Synopsys EQOS MAC at 0x4002_8000); offsets and bit
//! positions cross-checked against stm32h745xx.h, descriptor formats
//! against ST's stm32h7xx_hal_eth.h.
//!
//! Memory: the ETH DMA cannot reach the M7's DTCM (where this image's
//! data lives), so rings and buffers live in the DMA-reachable region
//! the board tree dedicates to ethernet (the `ETH_SRAM` export, a
//! slice of AXI SRAM on the DISCO), handed to [`Eth::up`] as data.
//! The M7 D-cache is on and no MPU region is spare (0 is
//! SRAM3, 1..15 are stack guards), so coherence is explicit: clean
//! before handing lines to the DMA, invalidate before reading them
//! back. Descriptors are spaced one per cache line (DSL=4) so a clean
//! of one descriptor can never write back a stale neighbour.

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

impl thyra_hal::MdioBus for Mdio {
    fn read(&mut self, phy: u8, reg: u8) -> Option<u16> {
        Mdio::read(self, phy, reg)
    }
    fn write(&mut self, phy: u8, reg: u8, value: u16) -> Option<()> {
        Mdio::write(self, phy, reg, value)
    }
}

// ---- frame TX/RX over the descriptor DMA -------------------------------

const MACCR: usize = ETH_BASE + 0x000;
const MACPFR: usize = ETH_BASE + 0x008;
const MACA0HR: usize = ETH_BASE + 0x300;
const MACA0LR: usize = ETH_BASE + 0x304;
const MTLTQOMR: usize = ETH_BASE + 0xD00;
const MTLRQOMR: usize = ETH_BASE + 0xD30;
const DMAMR: usize = ETH_BASE + 0x1000;
const DMACCR: usize = ETH_BASE + 0x1100;
const DMACTCR: usize = ETH_BASE + 0x1104;
const DMACRCR: usize = ETH_BASE + 0x1108;
const DMACTDLAR: usize = ETH_BASE + 0x1114;
const DMACRDLAR: usize = ETH_BASE + 0x111C;
const DMACTDTPR: usize = ETH_BASE + 0x1120;
const DMACRDTPR: usize = ETH_BASE + 0x1128;
const DMACTDRLR: usize = ETH_BASE + 0x112C;
const DMACRDRLR: usize = ETH_BASE + 0x1130;

const MACCR_RE: u32 = 1 << 0;
const MACCR_TE: u32 = 1 << 1;
const MACCR_DM: u32 = 1 << 13;
const MACCR_FES: u32 = 1 << 14;
const MTLTQOMR_TSF: u32 = 1 << 1;
const MTLRQOMR_RSF: u32 = 1 << 5;
const DMAMR_SWR: u32 = 1 << 0;

// Normal descriptors, formats per stm32h7xx_hal_eth.h.
const TDES2_B1L: u32 = 0x3FFF;
const TDES3_FL: u32 = 0x7FFF;
const TDES3_OWN: u32 = 1 << 31;
const TDES3_FD: u32 = 1 << 29;
const TDES3_LD: u32 = 1 << 28;
const RDES3_OWN: u32 = 1 << 31;
const RDES3_IOC: u32 = 1 << 30;
const RDES3_BUF1V: u32 = 1 << 24;
const RDES3_WB_CTXT: u32 = 1 << 30;
const RDES3_WB_FD: u32 = 1 << 29;
const RDES3_WB_LD: u32 = 1 << 28;
const RDES3_WB_ES: u32 = 1 << 15;
const RDES3_WB_PL: u32 = 0x7FFF;

const TX_COUNT: usize = 8;
const RX_COUNT: usize = 8;
/// One descriptor per 32-byte cache line: 16 architectural bytes plus
/// a DSL=4 (four-word) skip.
const DESC_STRIDE: usize = 32;
const BUF_LEN: usize = 1600; // max frame 1518, rounded to whole lines

/// Bytes the driver claims from the base of the RAM region the board
/// tree hands to [`Eth::up`] (descriptors, then buffers); the
/// platform owns everything above this offset.
pub const RAM_CLAIM: usize = 0x8000;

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
    rxbuf: usize,
}

impl Eth {
    /// Full MAC + DMA bring-up; `ram` is the DMA-reachable region the
    /// board tree dedicates to ethernet (the driver claims its first
    /// [`RAM_CLAIM`] bytes). The PHY must have negotiated already
    /// (the DMA reset needs the PHY's MII clocks: without a live link
    /// it never completes, hence the timeout).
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
            write_volatile(DMAMR as *mut u32, DMAMR_SWR);
            let mut ok = false;
            for _ in 0..1_000_000 {
                if read_volatile(DMAMR as *const u32) & DMAMR_SWR == 0 {
                    ok = true;
                    break;
                }
            }
            if !ok {
                return None;
            }

            // Rings: TX idle, every RX descriptor armed with its buffer.
            for i in 0..TX_COUNT {
                for w in 0..4 {
                    write_volatile(desc(txd, i, w), 0);
                }
                cache_op(DCCMVAC, txd + i * DESC_STRIDE, DESC_STRIDE);
            }
            for i in 0..RX_COUNT {
                write_volatile(desc(rxd, i, 0), (rxbuf + i * BUF_LEN) as u32);
                write_volatile(desc(rxd, i, 1), 0);
                write_volatile(desc(rxd, i, 2), 0);
                write_volatile(desc(rxd, i, 3), RDES3_OWN | RDES3_IOC | RDES3_BUF1V);
                cache_op(DCCMVAC, rxd + i * DESC_STRIDE, DESC_STRIDE);
                // No dirty lines may shadow a DMA-owned buffer.
                cache_op(DCIMVAC, rxbuf + i * BUF_LEN, BUF_LEN);
            }

            // DSL=4 words: 32-byte descriptor stride (one cache line).
            write_volatile(DMACCR as *mut u32, 4 << 18);
            write_volatile(DMACTCR as *mut u32, 32 << 16); // TPBL
            write_volatile(DMACRCR as *mut u32, (32 << 16) | ((BUF_LEN as u32) << 1));
            write_volatile(DMACTDLAR as *mut u32, txd as u32);
            write_volatile(DMACTDRLR as *mut u32, TX_COUNT as u32 - 1);
            write_volatile(DMACTDTPR as *mut u32, txd as u32);
            write_volatile(DMACRDLAR as *mut u32, rxd as u32);
            write_volatile(DMACRDRLR as *mut u32, RX_COUNT as u32 - 1);
            write_volatile(DMACRDTPR as *mut u32, (rxd + (RX_COUNT - 1) * DESC_STRIDE) as u32);

            // Store-and-forward both ways: whole frames, no underflow.
            write_volatile(MTLTQOMR as *mut u32, read_volatile(MTLTQOMR as *const u32) | MTLTQOMR_TSF);
            write_volatile(MTLRQOMR as *mut u32, read_volatile(MTLRQOMR as *const u32) | MTLRQOMR_RSF);

            // Perfect filter on our address + broadcast (reset MACPFR).
            write_volatile(MACPFR as *mut u32, 0);
            write_volatile(
                MACA0HR as *mut u32,
                (1 << 31) | (mac[5] as u32) << 8 | mac[4] as u32,
            );
            write_volatile(
                MACA0LR as *mut u32,
                (mac[3] as u32) << 24 | (mac[2] as u32) << 16 | (mac[1] as u32) << 8 | mac[0] as u32,
            );

            let mut cr = MACCR_RE | MACCR_TE;
            if speed100 {
                cr |= MACCR_FES;
            }
            if full_duplex {
                cr |= MACCR_DM;
            }
            write_volatile(MACCR as *mut u32, cr);
            write_volatile(DMACTCR as *mut u32, read_volatile(DMACTCR as *const u32) | 1);
            write_volatile(DMACRCR as *mut u32, read_volatile(DMACRCR as *const u32) | 1);
        }
        Some(Eth { tx_next: 0, rx_next: 0, txd, rxd, txbuf, rxbuf })
    }

    /// All-frames mode for sniffing; normal mode filters to our
    /// unicast address plus broadcast.
    pub fn set_promiscuous(&mut self, on: bool) {
        unsafe { write_volatile(MACPFR as *mut u32, if on { 1 } else { 0 }) };
    }

    /// Queue one frame (without FCS; the MAC appends it). Returns false
    /// if the ring is full or the frame does not fit a buffer.
    pub fn send(&mut self, frame: &[u8]) -> bool {
        if frame.len() > BUF_LEN {
            return false;
        }
        let i = self.tx_next;
        let d = self.txd + i * DESC_STRIDE;
        cache_op(DCIMVAC, d, DESC_STRIDE);
        if unsafe { read_volatile(desc(self.txd, i, 3)) } & TDES3_OWN != 0 {
            return false;
        }
        // Keep one slot always unarmed: with every descriptor owned by
        // the DMA the tail pointer would equal its current position,
        // which the engine reads as an EMPTY ring, and transmission
        // stops for good. Found by the speedtest flood: request/reply
        // traffic never had more than a couple in flight.
        let next = (i + 1) % TX_COUNT;
        cache_op(DCIMVAC, self.txd + next * DESC_STRIDE, DESC_STRIDE);
        if unsafe { read_volatile(desc(self.txd, next, 3)) } & TDES3_OWN != 0 {
            return false;
        }
        let buf = self.txbuf + i * BUF_LEN;
        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf as *mut u8, frame.len());
            cache_op(DCCMVAC, buf, frame.len());
            write_volatile(desc(self.txd, i, 0), buf as u32);
            write_volatile(desc(self.txd, i, 1), 0);
            write_volatile(desc(self.txd, i, 2), frame.len() as u32 & TDES2_B1L);
            write_volatile(
                desc(self.txd, i, 3),
                TDES3_OWN | TDES3_FD | TDES3_LD | (frame.len() as u32 & TDES3_FL),
            );
            cache_op(DCCMVAC, d, DESC_STRIDE);
            // Doorbell: tail is one past the last armed descriptor.
            let next = (i + 1) % TX_COUNT;
            write_volatile(DMACTDTPR as *mut u32, (self.txd + next * DESC_STRIDE) as u32);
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
            let d = self.rxd + i * DESC_STRIDE;
            cache_op(DCIMVAC, d, DESC_STRIDE);
            let rdes3 = unsafe { read_volatile(desc(self.rxd, i, 3)) };
            if rdes3 & RDES3_OWN != 0 {
                return None;
            }
            let buf = self.rxbuf + i * BUF_LEN;
            let mut got = None;
            // Context descriptors, split frames and error summaries all
            // just recycle the slot.
            if rdes3 & RDES3_WB_CTXT == 0
                && rdes3 & RDES3_WB_FD != 0
                && rdes3 & RDES3_WB_LD != 0
                && rdes3 & RDES3_WB_ES == 0
            {
                let pl = (rdes3 & RDES3_WB_PL) as usize;
                let len = pl.saturating_sub(4).min(out.len());
                cache_op(DCIMVAC, buf, len.max(1));
                unsafe { core::ptr::copy_nonoverlapping(buf as *const u8, out.as_mut_ptr(), len) };
                got = Some(len);
            }
            unsafe {
                cache_op(DCIMVAC, buf, BUF_LEN);
                write_volatile(desc(self.rxd, i, 0), buf as u32);
                write_volatile(desc(self.rxd, i, 1), 0);
                write_volatile(desc(self.rxd, i, 2), 0);
                write_volatile(desc(self.rxd, i, 3), RDES3_OWN | RDES3_IOC | RDES3_BUF1V);
                cache_op(DCCMVAC, d, DESC_STRIDE);
                // Doorbell with the descriptor BEHIND the one just
                // re-armed: after a full-ring overflow the DMA suspends
                // with its current pointer exactly here, and a tail
                // equal to current reads as an empty ring, leaving RX
                // suspended forever (a line-rate burst found this; the
                // cost is one descriptor of depth).
                let behind = self.rxd + ((i + RX_COUNT - 1) % RX_COUNT) * DESC_STRIDE;
                write_volatile(DMACRDTPR as *mut u32, behind as u32);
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
