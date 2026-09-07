//! The i.MX7's Fast Ethernet Controller, called FEC throughout NXP's
//! documentation, and its station management bus.
//!
//! The controller has two halves that are worth keeping apart. One is a
//! direct memory access engine that moves frames between memory and the
//! wire through two rings of descriptors. The other is a two wire
//! management bus, called MDIO, over which the controller talks to the
//! physical layer chip beside it: what speed the link negotiated,
//! whether it is up at all, and who the chip is. The management bus
//! works whether or not the data path does, which makes it the right
//! thing to bring up first, because it answers "is this wired the way I
//! think" without any memory being handed to hardware.
//!
//! Register offsets follow the i.MX7D reference manual's ENET chapter,
//! which is the same block Linux's `fec_main.c` and U-Boot's
//! `fec_mxc.c` drive.

use core::ptr::{read_volatile, write_volatile};

/// Interrupt event register, write one to clear.
const EIR: usize = 0x004;
/// Ethernet control register.
const ECR: usize = 0x024;
/// Management frame register: writing one starts a transfer.
const MMFR: usize = 0x040;
/// Management clock divider.
const MSCR: usize = 0x044;

/// The management transfer finished. It is the only event this half of
/// the driver waits on.
const EIR_MII: u32 = 1 << 23;

/// Management frame fields. The preamble and the turnaround are fixed
/// patterns the standard requires, not choices.
const MMFR_ST: u32 = 0b01 << 30;
const MMFR_OP_READ: u32 = 0b10 << 28;
const MMFR_OP_WRITE: u32 = 0b01 << 28;
const MMFR_TA: u32 = 0b10 << 16;

/// The management bus runs at 2.5 MHz at most, and the divider counts
/// in units of two peripheral clocks.
const MDC_HZ: u32 = 2_500_000;

/// How long to wait for one management transfer. At 2.5 MHz a frame is
/// 64 bits, so about 26 microseconds; this is far longer, and bounded
/// so that an absent controller cannot wedge the caller.
const MDIO_SPINS: u32 = 200_000;

pub struct Fec {
    base: usize,
}

impl Fec {
    /// # Safety
    /// `base` must be the controller's register block, mapped as device
    /// memory.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    fn r(&self, off: usize) -> u32 {
        // SAFETY: an offset within the block named at construction.
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn w(&self, off: usize, v: u32) {
        // SAFETY: as above.
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// Set the management clock divider from the peripheral clock, and
    /// report what it ended up as.
    ///
    /// A divider the previous boot stage already programmed is left
    /// alone. That is not laziness: the bootloader knows the rate of
    /// the clock feeding this block, and this code would have to model
    /// the whole clock tree to derive the same number. Where there is
    /// no such value to inherit, `ipg_hz` is used.
    pub fn mdio_setup(&self, ipg_hz: u32) -> u32 {
        if self.r(MSCR) & 0x7e == 0 {
            let div = ipg_hz.div_ceil(2 * MDC_HZ).clamp(1, 63);
            self.w(MSCR, div << 1);
        }
        self.r(MSCR)
    }

    /// Read one register of one physical layer chip. `None` when the
    /// controller never reports the transfer finished, which is what an
    /// unclocked block and an absent one both look like.
    pub fn mdio_read(&self, phy: u8, reg: u8) -> Option<u16> {
        self.mdio_go(MMFR_OP_READ | Self::addr(phy, reg))?;
        Some(self.r(MMFR) as u16)
    }

    /// Write one register of one physical layer chip.
    pub fn mdio_write(&self, phy: u8, reg: u8, val: u16) -> bool {
        self.mdio_go(MMFR_OP_WRITE | Self::addr(phy, reg) | val as u32).is_some()
    }

    fn addr(phy: u8, reg: u8) -> u32 {
        ((phy as u32 & 0x1f) << 23) | ((reg as u32 & 0x1f) << 18)
    }

    fn mdio_go(&self, frame: u32) -> Option<()> {
        // The completion flag latches, so a stale one from an earlier
        // transfer would end this one before it started.
        self.w(EIR, EIR_MII);
        self.w(MMFR, MMFR_ST | MMFR_TA | frame);
        let mut spins = MDIO_SPINS;
        while self.r(EIR) & EIR_MII == 0 {
            spins -= 1;
            if spins == 0 {
                return None;
            }
            core::hint::spin_loop();
        }
        self.w(EIR, EIR_MII);
        Some(())
    }

    /// `(control, management divider)`, for bring-up. A block whose
    /// clock gate is shut reads zeroes here rather than faulting, so
    /// these two words are the difference between "not configured" and
    /// "not powered".
    pub fn raw(&self) -> (u32, u32) {
        (self.r(ECR), self.r(MSCR))
    }
}

// ---- the data path ---------------------------------------------------------

/// Descriptor rings and frame buffers, in the order the driver lays
/// them out at the base of the region the board hands it.
const RX_COUNT: usize = 16;
const TX_COUNT: usize = 8;
/// A frame is at most 1522 bytes with its tag and checksum. The
/// controller wants the receive buffer size in units of 16, and both
/// rings use one size so the layout is one multiplication.
const BUF_LEN: usize = 1536;
/// Descriptors are eight bytes, but each ring starts on its own
/// 64 byte boundary, which is what the controller's ring pointers
/// require.
const RING_ALIGN: usize = 64;
const RX_RING: usize = 0;
const TX_RING: usize = (RX_COUNT * 8).next_multiple_of(RING_ALIGN);

/// Bytes the driver claims from the base of the region it is given.
pub const RAM_CLAIM: usize = 0x10000;

/// Buffer descriptor status bits, shared by both rings where the
/// meaning is the same.
const BD_READY: u16 = 1 << 15; // transmit: hand to the controller
const BD_EMPTY: u16 = 1 << 15; // receive: the same bit, the other way round
const BD_WRAP: u16 = 1 << 13;
const BD_LAST: u16 = 1 << 11;
const BD_TX_CRC: u16 = 1 << 10;

/// More control registers, for the data path.
const EIMR: usize = 0x008;
const RDAR: usize = 0x010;
const TDAR: usize = 0x014;
const MIBC: usize = 0x064;
const RCR: usize = 0x084;
const TCR: usize = 0x0c4;
const PALR: usize = 0x0e4;
const PAUR: usize = 0x0e8;
const OPD: usize = 0x0ec;
const TFWR: usize = 0x144;
const RDSR: usize = 0x180;
const TDSR: usize = 0x184;
const MRBR: usize = 0x188;

const ECR_RESET: u32 = 1 << 0;
const ECR_ETHEREN: u32 = 1 << 1;
/// 1000 Mbit/s. The bit is ignored at the slower rates.
const ECR_SPEED: u32 = 1 << 5;
/// Swap the bytes of descriptor accesses, so a little-endian core can
/// use the natural field order of a big-endian design.
const ECR_DBSWP: u32 = 1 << 8;

const RCR_MII_MODE: u32 = 1 << 2;
const RCR_RGMII_EN: u32 = 1 << 6;
/// Ten megabit, which the controller has to be told about separately
/// because it cannot see the negotiated rate.
const RCR_RMII_10T: u32 = 1 << 9;
const TCR_FDEN: u32 = 1 << 2;

/// The largest frame the receiver will accept.
const MAX_FRAME: u32 = 1522;

/// One descriptor, in the order the hardware reads it with byte
/// swapping on.
#[repr(C)]
struct Bd {
    len: u16,
    flags: u16,
    addr: u32,
}

/// The frame level interface. One instance owns both rings, polled
/// rather than interrupt driven, because the caller is a task that
/// pumps it while it waits.
///
/// Every byte the controller touches lives in memory the board maps
/// **non-cacheable**, which is why there is no cache maintenance
/// anywhere below. The controller is not in this core's coherency
/// domain and no amount of cleaning would make it so on every access;
/// giving it memory the core does not cache is the arrangement that has
/// no window in which the two disagree.
pub struct Eth {
    base: usize,
    rx: usize,
    tx: usize,
    rxbuf: usize,
    txbuf: usize,
    rx_next: usize,
    tx_next: usize,
}

impl Eth {
    /// Bring the controller and both rings up. `ram` must be
    /// DMA-reachable and mapped non-cacheable, and the driver claims
    /// its first [`RAM_CLAIM`] bytes.
    ///
    /// The station address is read out of the controller before the
    /// reset that clears it, so the address the previous boot stage
    /// programmed is the one this driver keeps using. That is
    /// deliberate: the address belongs to the board, it is already
    /// correct, and deriving it again from the fuses would be a second
    /// answer to a question that already has one.
    pub fn up(
        base: usize,
        ram: &thyra_hal::dt::MemRegion,
        speed: crate::phy::Speed,
        full_duplex: bool,
    ) -> Result<(Eth, [u8; 6]), &'static str> {
        if ram.len < RAM_CLAIM {
            return Err("the region given to the Ethernet driver is too small");
        }
        let dev = Eth {
            base,
            rx: ram.base + RX_RING,
            tx: ram.base + TX_RING,
            rxbuf: ram.base + 0x1000,
            txbuf: ram.base + 0x1000 + RX_COUNT * BUF_LEN,
            rx_next: 0,
            tx_next: 0,
        };

        let mac = dev.station_address();
        if mac == [0; 6] {
            return Err("no station address: the boot stage left none in the controller");
        }

        dev.w(ECR, ECR_RESET);
        let mut spins = 100_000;
        while dev.r(ECR) & ECR_RESET != 0 {
            spins -= 1;
            if spins == 0 {
                return Err("the Ethernet controller did not come out of reset");
            }
            core::hint::spin_loop();
        }

        // No interrupts: this driver is polled, and a controller that
        // raises an unclaimed line would storm.
        dev.w(EIMR, 0);
        dev.w(EIR, u32::MAX);
        dev.w(MIBC, 1 << 31); // the statistics counters stay parked
        dev.set_station_address(&mac);

        dev.rings_init();
        dev.w(RDSR, dev.rx as u32);
        dev.w(TDSR, dev.tx as u32);
        dev.w(MRBR, BUF_LEN as u32);
        // Store and forward, so a frame leaves only once it is whole.
        dev.w(TFWR, 1 << 8);
        // The pause frame quantum, which only matters once flow control
        // is asked for, and costs nothing to set correctly now.
        dev.w(OPD, 0x0000_ffff);

        let mut rcr = (MAX_FRAME << 16) | RCR_MII_MODE | RCR_RGMII_EN;
        if speed == crate::phy::Speed::M10 {
            rcr |= RCR_RMII_10T;
        }
        dev.w(RCR, rcr);
        dev.w(TCR, if full_duplex { TCR_FDEN } else { 0 });

        let mut ecr = ECR_DBSWP | ECR_ETHEREN;
        if speed == crate::phy::Speed::M1000 {
            ecr |= ECR_SPEED;
        }
        dev.w(ECR, ecr);
        // Tell the receiver its ring is armed. Until this the
        // controller does not look at it.
        dev.w(RDAR, 1 << 24);
        Ok((dev, mac))
    }

    /// The address the controller currently answers to.
    pub fn station_address(&self) -> [u8; 6] {
        let lo = self.r(PALR);
        let hi = self.r(PAUR);
        [
            (lo >> 24) as u8,
            (lo >> 16) as u8,
            (lo >> 8) as u8,
            lo as u8,
            (hi >> 24) as u8,
            (hi >> 16) as u8,
        ]
    }

    fn set_station_address(&self, mac: &[u8; 6]) {
        self.w(
            PALR,
            u32::from_be_bytes([mac[0], mac[1], mac[2], mac[3]]),
        );
        // The low half of this register is the pause frame type, which
        // the standard fixes at 0x8808.
        self.w(PAUR, ((mac[4] as u32) << 24) | ((mac[5] as u32) << 16) | 0x8808);
    }

    fn r(&self, off: usize) -> u32 {
        // SAFETY: an offset within the block named at construction.
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    fn w(&self, off: usize, v: u32) {
        // SAFETY: as above.
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    fn bd(&self, ring: usize, i: usize) -> *mut Bd {
        (ring + i * core::mem::size_of::<Bd>()) as *mut Bd
    }

    fn rings_init(&self) {
        for i in 0..RX_COUNT {
            let wrap = if i == RX_COUNT - 1 { BD_WRAP } else { 0 };
            // SAFETY: within the region the caller vouched for, and no
            // other owner exists until the controller is enabled below.
            unsafe {
                write_volatile(
                    self.bd(self.rx, i),
                    Bd {
                        len: 0,
                        flags: BD_EMPTY | wrap,
                        addr: (self.rxbuf + i * BUF_LEN) as u32,
                    },
                );
            }
        }
        for i in 0..TX_COUNT {
            let wrap = if i == TX_COUNT - 1 { BD_WRAP } else { 0 };
            // SAFETY: as above.
            unsafe {
                write_volatile(
                    self.bd(self.tx, i),
                    Bd { len: 0, flags: wrap, addr: (self.txbuf + i * BUF_LEN) as u32 },
                );
            }
        }
    }

    /// `(control, receive control, transmit control)`, for bring-up.
    pub fn regs(&self) -> (u32, u32, u32) {
        (self.r(ECR), self.r(RCR), self.r(TCR))
    }
}

impl thyra_hal::EthDevice for Eth {
    fn send(&mut self, frame: &[u8]) -> bool {
        if frame.len() > BUF_LEN {
            return false;
        }
        let bd = self.bd(self.tx, self.tx_next);
        // SAFETY: a descriptor of this instance's own ring.
        let flags = unsafe { read_volatile(core::ptr::addr_of!((*bd).flags)) };
        if flags & BD_READY != 0 {
            return false; // the controller still owns it
        }
        // SAFETY: the buffer belongs to this descriptor, which the
        // controller has handed back.
        unsafe {
            let buf = (self.txbuf + self.tx_next * BUF_LEN) as *mut u8;
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf, frame.len());
            write_volatile(core::ptr::addr_of_mut!((*bd).len), frame.len() as u16);
            let wrap = flags & BD_WRAP;
            write_volatile(
                core::ptr::addr_of_mut!((*bd).flags),
                BD_READY | BD_LAST | BD_TX_CRC | wrap,
            );
        }
        self.tx_next = (self.tx_next + 1) % TX_COUNT;
        // Every hand-off is announced: the controller stops looking at
        // the ring when it finds nothing ready, and this is what starts
        // it again.
        self.w(TDAR, 1 << 24);
        true
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        let bd = self.bd(self.rx, self.rx_next);
        // SAFETY: a descriptor of this instance's own ring.
        let (flags, len) = unsafe {
            (
                read_volatile(core::ptr::addr_of!((*bd).flags)),
                read_volatile(core::ptr::addr_of!((*bd).len)),
            )
        };
        if flags & BD_EMPTY != 0 {
            return None; // still the controller's
        }
        // The length the controller reports includes the frame check
        // sequence it verified, which the caller has no use for.
        let len = (len as usize).saturating_sub(4).min(out.len());
        // SAFETY: the buffer this descriptor names, now ours.
        unsafe {
            let buf = (self.rxbuf + self.rx_next * BUF_LEN) as *const u8;
            core::ptr::copy_nonoverlapping(buf, out.as_mut_ptr(), len);
            write_volatile(
                core::ptr::addr_of_mut!((*bd).flags),
                BD_EMPTY | (flags & BD_WRAP),
            );
        }
        self.rx_next = (self.rx_next + 1) % RX_COUNT;
        self.w(RDAR, 1 << 24);
        Some(len)
    }
}

impl thyra_hal::MdioBus for Fec {
    fn read(&mut self, phy: u8, reg: u8) -> Option<u16> {
        Fec::mdio_read(self, phy, reg)
    }

    fn write(&mut self, phy: u8, reg: u8, value: u16) -> Option<()> {
        Fec::mdio_write(self, phy, reg, value).then_some(())
    }
}

/// The registers every physical layer chip has, whoever made it.
pub mod phy {
    /// Basic control: reset, speed and duplex, restart negotiation.
    pub const BMCR: u8 = 0;
    /// Basic status: bit 2 is the link, bit 5 says negotiation is done.
    pub const BMSR: u8 = 1;
    /// The two halves of the chip's identity.
    pub const ID1: u8 = 2;
    pub const ID2: u8 = 3;

    pub const BMSR_LINK: u16 = 1 << 2;
    pub const BMSR_ANEG_DONE: u16 = 1 << 5;
}
