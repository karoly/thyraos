//! The Synopsys DesignWare EQOS Ethernet MAC, as several vendors ship
//! it: ST calls it ETH on the STM32H7, NXP calls it ENET on the MCX N,
//! and the register map is the same IP in both. The station-management
//! interface and a polled frame path over the descriptor DMA live here
//! once; what differs per part is the base address, whose clocks and
//! pads to turn on, and whether the core has a data cache to keep
//! coherent. Those stay with the family.
//!
//! Offsets and bit positions were first written against RM0399 and
//! `stm32h745xx.h` with descriptor formats from ST's
//! `stm32h7xx_hal_eth.h`, then checked against NXP's `MCXN947` header,
//! where every one of them agrees.
//!
//! Coherence is the caller's to describe. A part whose core has a data
//! cache (the STM32H7's M7) passes the two maintenance operations and
//! the driver cleans before handing lines to the DMA and invalidates
//! before reading them back; a part whose core has none (the MCX N's
//! M33) passes [`COHERENT`] and the same code does nothing. Descriptors
//! are spaced one per cache line (DSL=4) either way, so a clean of one
//! descriptor can never write back a stale neighbour.

use core::ptr::{read_volatile, write_volatile};

// ---- register offsets from the block's base --------------------------------

const MACCR: usize = 0x000;
const MACPFR: usize = 0x008;
const MACRXQCTRL0: usize = 0x0A0;
const MACHWFEAT1: usize = 0x120;
const MACMDIOAR: usize = 0x200;
const MACMDIODR: usize = 0x204;
const MACA0HR: usize = 0x300;
const MACA0LR: usize = 0x304;
const MTLTQOMR: usize = 0xD00;
const MTLRQOMR: usize = 0xD30;
const DMAMR: usize = 0x1000;
const DMACCR: usize = 0x1100;
const DMACTCR: usize = 0x1104;
const DMACRCR: usize = 0x1108;
const DMACTDLAR: usize = 0x1114;
const DMACRDLAR: usize = 0x111C;
const DMACTDTPR: usize = 0x1120;
const DMACRDTPR: usize = 0x1128;
const DMACTDRLR: usize = 0x112C;
const DMACRDRLR: usize = 0x1130;

const MB: u32 = 1 << 0; // MII busy
const MOC_WR: u32 = 0b01 << 2;
const MOC_RD: u32 = 0b11 << 2;

const MACCR_RE: u32 = 1 << 0;
const MACCR_TE: u32 = 1 << 1;
const MACCR_DM: u32 = 1 << 13;
const MACCR_FES: u32 = 1 << 14;
const MTLTQOMR_TSF: u32 = 1 << 1;
/// `TXQEN`, bits 3:2 of the transmit queue's operation mode: 0b10 is
/// "enabled". It resets to disabled on NXP's copy of this IP, and a
/// disabled queue accepts nothing (MEASURED on the FRDM-MCXN947).
const MTLTQOMR_TXQEN: u32 = 0b10 << 2;
const MTLRQOMR_RSF: u32 = 1 << 5;
/// `RXQ0EN`, bits 1:0 of `MAC_RXQ_CTRL0`: 0b10 hands queue 0 to the
/// DMA. It also resets to disabled, and then every frame the MAC
/// receives is dropped before the DMA ever sees it.
const MACRXQCTRL0_RXQ0EN_DMA: u32 = 0b10;
const DMAMR_SWR: u32 = 1 << 0;

// Normal descriptors, formats per ST's `stm32h7xx_hal_eth.h`; the same
// words on NXP's copy of the IP.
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

/// Bytes the driver takes from the base of the RAM it is handed
/// (descriptors, then buffers).
pub const RAM_CLAIM: usize = 0x8000;

/// How to keep the DMA's memory coherent with the core.
///
/// `None` on a core with no data cache, which is most Cortex-M parts;
/// the two operations on one that has (the architectural
/// clean-by-address and invalidate-by-address).
#[derive(Clone, Copy)]
pub struct Coherence {
    pub clean: Option<fn(usize, usize)>,
    pub invalidate: Option<fn(usize, usize)>,
}

/// A core whose loads and stores the DMA sees without help.
pub const COHERENT: Coherence = Coherence { clean: None, invalidate: None };

impl Coherence {
    fn clean(&self, addr: usize, len: usize) {
        if let Some(f) = self.clean {
            f(addr, len);
        }
    }

    fn invalidate(&self, addr: usize, len: usize) {
        if let Some(f) = self.invalidate {
            f(addr, len);
        }
    }
}

/// The station-management bus: clause-22 reads and writes to a PHY.
pub struct Mdio {
    base: usize,
    /// The `CR` field of `MACMDIOAR`, which divides the block's CSR
    /// clock down to an MDC below the 2.5 MHz the standard allows.
    /// Its encoding is a table in every vendor's manual, so the
    /// family picks the entry for its own clock.
    cr: u32,
}

impl Mdio {
    /// # Safety
    /// `base` must be this part's EQOS block, with its clocks already
    /// on and its pads already routed.
    pub const unsafe fn new(base: usize, cr: u32) -> Mdio {
        Mdio { base, cr }
    }

    fn transact(&mut self, cmd: u32) -> Option<()> {
        // SAFETY: the base is the caller's, checked at construction.
        unsafe {
            write_volatile((self.base + MACMDIOAR) as *mut u32, cmd | MB);
            // The busy bit must be seen up before it is waited down: an
            // optimized build reads it back before the block has raised
            // it, and would take the frame as done before it started.
            for _ in 0..1000 {
                if read_volatile((self.base + MACMDIOAR) as *const u32) & MB != 0 {
                    break;
                }
            }
            // A clause-22 frame is 64 MDC cycles, tens of microseconds;
            // the bound only exists so a dead MAC cannot hang a shell.
            for _ in 0..1_000_000 {
                if read_volatile((self.base + MACMDIOAR) as *const u32) & MB == 0 {
                    return Some(());
                }
            }
        }
        None
    }

    /// Clause-22 register read; `None` if the MAC never clears busy.
    /// (An absent PHY still "answers": the bus floats to 0xFFFF.)
    pub fn read(&mut self, phy: u8, reg: u8) -> Option<u16> {
        self.transact(((phy as u32) << 21) | ((reg as u32) << 16) | self.cr | MOC_RD)?;
        Some(unsafe { read_volatile((self.base + MACMDIODR) as *const u32) } as u16)
    }

    pub fn write(&mut self, phy: u8, reg: u8, value: u16) -> Option<()> {
        unsafe { write_volatile((self.base + MACMDIODR) as *mut u32, value as u32) };
        self.transact(((phy as u32) << 21) | ((reg as u32) << 16) | self.cr | MOC_WR)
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

fn desc(base: usize, i: usize, word: usize) -> *mut u32 {
    (base + i * DESC_STRIDE + 4 * word) as *mut u32
}

/// The frame-level interface. One instance owns the rings; polled, no
/// interrupts: callers pump [`Eth::recv`] while they wait.
pub struct Eth {
    base: usize,
    coherence: Coherence,
    tx_next: usize,
    rx_next: usize,
    txd: usize,
    rxd: usize,
    txbuf: usize,
    rxbuf: usize,
}

impl Eth {
    /// Full MAC and DMA bring-up.
    ///
    /// `ram` is memory the DMA can reach, of which the first
    /// [`RAM_CLAIM`] bytes are taken for rings and buffers. The PHY
    /// must have negotiated already: the DMA reset needs the MII
    /// clocks, and without a live link it never completes, which is
    /// what the timeout is for.
    ///
    /// # Safety
    /// `base` must be this part's EQOS block, clocked and out of
    /// reset, and `ram` must be memory nothing else is using.
    pub unsafe fn up(
        base: usize,
        coherence: Coherence,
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
        let r = |off: usize| (base + off) as *mut u32;
        unsafe {
            write_volatile(r(DMAMR), DMAMR_SWR);
            // See the reset bit up before waiting for it to clear: read
            // back too soon, it is still clear, and the rings and the
            // channel would be programmed while the reset is in flight
            // (the release build did exactly that: the MAC came up, the
            // DMA never fetched a descriptor).
            for _ in 0..1000 {
                if read_volatile(r(DMAMR)) & DMAMR_SWR != 0 {
                    break;
                }
            }
            let mut ok = false;
            for _ in 0..1_000_000 {
                if read_volatile(r(DMAMR)) & DMAMR_SWR == 0 {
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
                coherence.clean(txd + i * DESC_STRIDE, DESC_STRIDE);
            }
            for i in 0..RX_COUNT {
                write_volatile(desc(rxd, i, 0), (rxbuf + i * BUF_LEN) as u32);
                write_volatile(desc(rxd, i, 1), 0);
                write_volatile(desc(rxd, i, 2), 0);
                write_volatile(desc(rxd, i, 3), RDES3_OWN | RDES3_IOC | RDES3_BUF1V);
                coherence.clean(rxd + i * DESC_STRIDE, DESC_STRIDE);
                // No dirty lines may shadow a DMA-owned buffer.
                coherence.invalidate(rxbuf + i * BUF_LEN, BUF_LEN);
            }

            // DSL=4 words: 32-byte descriptor stride (one cache line).
            write_volatile(r(DMACCR), 4 << 18);
            write_volatile(r(DMACTCR), 32 << 16); // TPBL
            write_volatile(r(DMACRCR), (32 << 16) | ((BUF_LEN as u32) << 1));
            write_volatile(r(DMACTDLAR), txd as u32);
            write_volatile(r(DMACTDRLR), TX_COUNT as u32 - 1);
            write_volatile(r(DMACTDTPR), txd as u32);
            write_volatile(r(DMACRDLAR), rxd as u32);
            write_volatile(r(DMACRDRLR), RX_COUNT as u32 - 1);
            write_volatile(r(DMACRDTPR), (rxd + (RX_COUNT - 1) * DESC_STRIDE) as u32);

            // Store-and-forward both ways (whole frames, no underflow),
            // each queue given the whole of its FIFO and switched on.
            // The sizes come from the block's own feature register, in
            // its units of 256 bytes less one, so a part with a
            // different FIFO gets the right answer without being asked.
            let feat1 = read_volatile(r(MACHWFEAT1));
            let tx_fifo = 128usize << ((feat1 >> 6) & 0x1F);
            let rx_fifo = 128usize << (feat1 & 0x1F);
            let tqs = (tx_fifo / 256).saturating_sub(1) as u32;
            let rqs = (rx_fifo / 256).saturating_sub(1) as u32;
            write_volatile(r(MTLTQOMR), MTLTQOMR_TSF | MTLTQOMR_TXQEN | (tqs << 16));
            write_volatile(r(MTLRQOMR), MTLRQOMR_RSF | (rqs << 20));
            write_volatile(r(MACRXQCTRL0), MACRXQCTRL0_RXQ0EN_DMA);

            // Perfect filter on our address plus broadcast (reset MACPFR).
            write_volatile(r(MACPFR), 0);
            write_volatile(r(MACA0HR), (1 << 31) | (mac[5] as u32) << 8 | mac[4] as u32);
            write_volatile(
                r(MACA0LR),
                (mac[3] as u32) << 24 | (mac[2] as u32) << 16 | (mac[1] as u32) << 8 | mac[0] as u32,
            );

            let mut cr = MACCR_RE | MACCR_TE;
            if speed100 {
                cr |= MACCR_FES;
            }
            if full_duplex {
                cr |= MACCR_DM;
            }
            write_volatile(r(MACCR), cr);
            write_volatile(r(DMACTCR), read_volatile(r(DMACTCR)) | 1);
            write_volatile(r(DMACRCR), read_volatile(r(DMACRCR)) | 1);
        }
        Some(Eth { base, coherence, tx_next: 0, rx_next: 0, txd, rxd, txbuf, rxbuf })
    }

    /// All-frames mode for sniffing; normal mode filters to our
    /// unicast address plus broadcast.
    pub fn set_promiscuous(&mut self, on: bool) {
        unsafe { write_volatile((self.base + MACPFR) as *mut u32, if on { 1 } else { 0 }) };
    }

    /// Queue one frame (without the check sequence; the MAC appends
    /// it). False if the ring is full or the frame does not fit.
    pub fn send(&mut self, frame: &[u8]) -> bool {
        if frame.len() > BUF_LEN {
            return false;
        }
        let i = self.tx_next;
        let d = self.txd + i * DESC_STRIDE;
        self.coherence.invalidate(d, DESC_STRIDE);
        if unsafe { read_volatile(desc(self.txd, i, 3)) } & TDES3_OWN != 0 {
            return false;
        }
        // Keep one slot always unarmed: with every descriptor owned by
        // the DMA the tail pointer would equal its current position,
        // which the engine reads as an EMPTY ring, and transmission
        // stops for good. Found by a flood on the DISCO; request and
        // reply traffic never had more than a couple in flight.
        let next = (i + 1) % TX_COUNT;
        self.coherence.invalidate(self.txd + next * DESC_STRIDE, DESC_STRIDE);
        if unsafe { read_volatile(desc(self.txd, next, 3)) } & TDES3_OWN != 0 {
            return false;
        }
        let buf = self.txbuf + i * BUF_LEN;
        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf as *mut u8, frame.len());
            self.coherence.clean(buf, frame.len());
            // The frame must be in memory before the DMA owns the
            // descriptor: the copy above is plain stores, which the
            // compiler may otherwise sink past the volatile writes below
            // (the release build did, and no frame ever left the MAC).
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            write_volatile(desc(self.txd, i, 0), buf as u32);
            write_volatile(desc(self.txd, i, 1), 0);
            write_volatile(desc(self.txd, i, 2), frame.len() as u32 & TDES2_B1L);
            write_volatile(
                desc(self.txd, i, 3),
                TDES3_OWN | TDES3_FD | TDES3_LD | (frame.len() as u32 & TDES3_FL),
            );
            self.coherence.clean(d, DESC_STRIDE);
            // Doorbell: tail is one past the last armed descriptor.
            write_volatile(
                (self.base + DMACTDTPR) as *mut u32,
                (self.txd + next * DESC_STRIDE) as u32,
            );
        }
        self.tx_next = next;
        true
    }

    /// Take the next received frame, the check sequence stripped off
    /// the length. `None` when the ring is empty; errored frames are
    /// dropped silently and the slot re-armed.
    pub fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            let i = self.rx_next;
            let d = self.rxd + i * DESC_STRIDE;
            self.coherence.invalidate(d, DESC_STRIDE);
            let rdes3 = unsafe { read_volatile(desc(self.rxd, i, 3)) };
            if rdes3 & RDES3_OWN != 0 {
                return None;
            }
            // The payload is read only after the DMA gave the slot back:
            // the plain loads below must not be hoisted above the check.
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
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
                self.coherence.invalidate(buf, len.max(1));
                unsafe { core::ptr::copy_nonoverlapping(buf as *const u8, out.as_mut_ptr(), len) };
                got = Some(len);
            }
            unsafe {
                self.coherence.invalidate(buf, BUF_LEN);
                write_volatile(desc(self.rxd, i, 0), buf as u32);
                write_volatile(desc(self.rxd, i, 1), 0);
                write_volatile(desc(self.rxd, i, 2), 0);
                write_volatile(desc(self.rxd, i, 3), RDES3_OWN | RDES3_IOC | RDES3_BUF1V);
                self.coherence.clean(d, DESC_STRIDE);
                // Doorbell with the descriptor BEHIND the one just
                // re-armed: after a full-ring overflow the DMA suspends
                // with its current pointer exactly here, and a tail
                // equal to current reads as an empty ring, leaving RX
                // suspended forever (a line-rate burst found this; the
                // cost is one descriptor of depth).
                let behind = self.rxd + ((i + RX_COUNT - 1) % RX_COUNT) * DESC_STRIDE;
                write_volatile((self.base + DMACRDTPR) as *mut u32, behind as u32);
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
