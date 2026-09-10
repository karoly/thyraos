//! SPI-NOR flash over any [`thyra_hal::SpiBus`]: the classic
//! JEDEC command set (RDID, READ, page program, 4 KiB subsector
//! erase) every serial NOR since the last century answers, so like
//! the ethernet PHY layer it lives with the board-level silicon,
//! not under an MCU family. Chip select is a GPIO the caller hands
//! over: transactions assert it around command + payload.
//!
//! The 512-byte [`thyra_hal::BlockDevice`] view does read-modify-
//! write at erase granularity: a block write pulls the surrounding
//! 4 KiB subsector, patches it, erases, and programs it back page
//! by page. Slow and honest; NOR is not a disk, and the shell-driven
//! writes this serves are rare.

use core::cell::UnsafeCell;

use thyra_hal::{BlockDevice, BusError, Flash, OutputPin, SpiBus};

const CMD_RDID: u8 = 0x9F;
const CMD_READ: u8 = 0x03;
const CMD_RDSR: u8 = 0x05;
const CMD_WREN: u8 = 0x06;
const CMD_PP: u8 = 0x02;
const CMD_SSE_4K: u8 = 0x20;
const CMD_RUID: u8 = 0x4B;

const SR_WIP: u8 = 1 << 0;

pub const PAGE: usize = 256;
pub const SUBSECTOR: usize = 4096;

pub struct SpiNor<B: SpiBus, CS: OutputPin> {
    bus: B,
    cs: CS,
    /// Device size in bytes, from the JEDEC capacity byte.
    pub size: usize,
    id: [u8; 3],
}

impl<B: SpiBus, CS: OutputPin> SpiNor<B, CS> {
    /// Probe the chip: reads the JEDEC id and sizes the device from
    /// its capacity byte (2^n). Returns the (manufacturer, type,
    /// capacity) triple alongside the driver, or None when the bus
    /// floats (0x00/0xFF in every position).
    pub fn probe(bus: B, mut cs: CS) -> Option<(Self, [u8; 3])> {
        cs.set_high();
        let mut nor = SpiNor { bus, cs, size: 0, id: [0; 3] };
        let mut id = [0u8; 3];
        nor.txn(&[CMD_RDID], &mut id).ok()?;
        if id == [0, 0, 0] || id == [0xFF, 0xFF, 0xFF] {
            return None;
        }
        // Capacity byte is log2 of the size in bytes (0x16 = 4 MiB);
        // clamp to something sane so a garbled read cannot wrap.
        if !(0x10..=0x1A).contains(&id[2]) {
            return None;
        }
        nor.size = 1usize << id[2];
        nor.id = id;
        Some((nor, id))
    }

    /// The chip's 64-bit factory serial (`0x4B`, four dummy bytes and
    /// then eight out), when the fitted part has one.
    ///
    /// Not every NOR implements it: Winbond and Macronix parts do,
    /// several others ignore the command and clock out a constant.
    /// A run of all-zero or all-one bytes is therefore read as "this
    /// chip has no serial" rather than as a serial, because a board
    /// that took the constant for an identity would give every board
    /// like it the same one.
    pub fn unique_id(&mut self) -> Option<[u8; 8]> {
        let mut id = [0u8; 8];
        self.txn(&[CMD_RUID, 0, 0, 0, 0], &mut id).ok()?;
        if id == [0; 8] || id == [0xFF; 8] {
            return None;
        }
        Some(id)
    }

    /// The (manufacturer, type, capacity) triple `probe` read.
    pub fn jedec_id(&self) -> [u8; 3] {
        self.id
    }

    /// One CS-framed transaction: write `tx`, then clock `rx` in.
    fn txn(&mut self, tx: &[u8], rx: &mut [u8]) -> Result<(), BusError> {
        self.cs.set_low();
        let r = self
            .bus
            .write(tx)
            .and_then(|()| if rx.is_empty() { Ok(()) } else { self.bus.transfer(&[], rx) });
        self.cs.set_high();
        r
    }

    fn addr_cmd(cmd: u8, addr: usize) -> [u8; 4] {
        [cmd, (addr >> 16) as u8, (addr >> 8) as u8, addr as u8]
    }

    fn wait_idle(&mut self) -> Result<(), BusError> {
        // A page program is ~ms, a subsector erase up to ~800 ms on
        // the N25Q; the bound is patience, not protocol.
        for _ in 0..4_000_000 {
            let mut sr = [0u8; 1];
            self.txn(&[CMD_RDSR], &mut sr)?;
            if sr[0] & SR_WIP == 0 {
                return Ok(());
            }
        }
        Err(BusError::Timeout)
    }

    pub fn read(&mut self, addr: usize, buf: &mut [u8]) -> Result<(), BusError> {
        self.txn(&Self::addr_cmd(CMD_READ, addr), buf)
    }

    /// Erase the 4 KiB subsector containing `addr`.
    pub fn erase_subsector(&mut self, addr: usize) -> Result<(), BusError> {
        self.txn(&[CMD_WREN], &mut [])?;
        self.txn(&Self::addr_cmd(CMD_SSE_4K, addr & !(SUBSECTOR - 1)), &mut [])?;
        self.wait_idle()
    }

    /// Program up to one page; `addr` and `data` must not cross a
    /// page boundary (the chip wraps within the page if they do).
    pub fn program_page(&mut self, addr: usize, data: &[u8]) -> Result<(), BusError> {
        debug_assert!(addr % PAGE + data.len() <= PAGE);
        self.txn(&[CMD_WREN], &mut [])?;
        self.cs.set_low();
        let r = self
            .bus
            .write(&Self::addr_cmd(CMD_PP, addr))
            .and_then(|()| self.bus.write(data));
        self.cs.set_high();
        r?;
        self.wait_idle()
    }

    /// 512-byte blocks the filesystem layer understands.
    pub fn blocks(&self) -> u32 {
        (self.size / 512) as u32
    }

    pub fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError> {
        let addr = lba as usize * 512;
        if addr + 512 > self.size {
            return Err(BusError::Bus); // caller range error, not a device NAK
        }
        self.read(addr, buf)
    }

    /// Write through `scratch` (one subsector of RAM the caller owns).
    /// Three speeds, checked in order: identical data is a no-op; data
    /// reachable by clearing bits alone (NOR programs 1 to 0 freely,
    /// so anything landing on erased 0xFF space, e.g. a fresh mkfs) is
    /// programmed straight in; only a true rewrite pays for the full
    /// subsector read-erase-program cycle.
    pub fn write_block(
        &mut self,
        lba: u32,
        buf: &[u8; 512],
        scratch: &mut [u8; SUBSECTOR],
    ) -> Result<(), BusError> {
        let addr = lba as usize * 512;
        if addr + 512 > self.size {
            return Err(BusError::Bus); // caller range error, not a device NAK
        }
        let mut old = [0u8; 512];
        self.read(addr, &mut old)?;
        if old == *buf {
            return Ok(());
        }
        if old.iter().zip(buf).all(|(o, n)| o & n == *n) {
            for page in 0..512 / PAGE {
                self.program_page(addr + page * PAGE, &buf[page * PAGE..(page + 1) * PAGE])?;
            }
            return Ok(());
        }
        let base = addr & !(SUBSECTOR - 1);
        let off = addr - base;
        self.read(base, scratch)?;
        scratch[off..off + 512].copy_from_slice(buf);
        self.erase_subsector(base)?;
        for page in 0..SUBSECTOR / PAGE {
            self.program_page(base + page * PAGE, &scratch[page * PAGE..(page + 1) * PAGE])?;
        }
        Ok(())
    }
}


/// One subsector of RAM for [`BlockNor`]'s rewrite path, declared as a
/// `static` by the board. Its own static on purpose: a 4 KiB value
/// materializing on a task stack on its way into a handle was a hard
/// fault on the XMC4700 (the MPU guard slots were exhausted, so the
/// overflow faulted raw instead of being caught).
pub struct Scratch(UnsafeCell<[u8; SUBSECTOR]>);

// SAFETY: a `Scratch` is only reached through the one `BlockNor` built
// over it, and that lives behind a single lock (the device registry's
// handle), so no two paths touch the buffer at once.
unsafe impl Sync for Scratch {}

impl Scratch {
    pub const fn new() -> Self {
        Self(UnsafeCell::new([0; SUBSECTOR]))
    }
}

impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

/// A [`SpiNor`] as a [`BlockDevice`]: the driver plus the scratch its
/// read-modify-write needs, so a caller sees plain 512-byte blocks.
pub struct BlockNor<B: SpiBus, CS: OutputPin> {
    nor: SpiNor<B, CS>,
    scratch: &'static Scratch,
}

impl<B: SpiBus, CS: OutputPin> BlockNor<B, CS> {
    /// Pair a probed chip with its scratch. One `BlockNor` per
    /// `Scratch`, and reach it through one lock (see [`Scratch`]).
    pub fn new(nor: SpiNor<B, CS>, scratch: &'static Scratch) -> Self {
        Self { nor, scratch }
    }

    /// The chip itself, for diagnostics (`flashid`).
    pub fn nor(&mut self) -> &mut SpiNor<B, CS> {
        &mut self.nor
    }
}

impl<B: SpiBus, CS: OutputPin> BlockDevice for BlockNor<B, CS> {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError> {
        self.nor.read_block(lba, buf)
    }

    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError> {
        // SAFETY: exclusive by construction (see `Scratch`); `&mut self`
        // proves no other borrow of this BlockNor is live.
        let scratch = unsafe { &mut *self.scratch.0.get() };
        self.nor.write_block(lba, buf, scratch)
    }

    fn blocks(&mut self) -> u32 {
        self.nor.blocks()
    }
}

impl<B: SpiBus, CS: OutputPin> Flash for SpiNor<B, CS> {
    fn block_size(&self) -> u32 {
        SUBSECTOR as u32
    }

    fn block_count(&self) -> u32 {
        (self.size / SUBSECTOR) as u32
    }

    fn read(&mut self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), BusError> {
        let addr = block as usize * SUBSECTOR + off as usize;
        if addr + buf.len() > self.size {
            return Err(BusError::Bus);
        }
        SpiNor::read(self, addr, buf)
    }

    /// Page programs, split at page boundaries, so a caller may write
    /// any byte range inside the block.
    fn program(&mut self, block: u32, off: u32, data: &[u8]) -> Result<(), BusError> {
        let mut addr = block as usize * SUBSECTOR + off as usize;
        if off as usize + data.len() > SUBSECTOR || addr + data.len() > self.size {
            return Err(BusError::Bus);
        }
        let mut rest = data;
        while !rest.is_empty() {
            let room = PAGE - addr % PAGE;
            let n = rest.len().min(room);
            self.program_page(addr, &rest[..n])?;
            addr += n;
            rest = &rest[n..];
        }
        Ok(())
    }

    fn erase(&mut self, block: u32) -> Result<(), BusError> {
        let addr = block as usize * SUBSECTOR;
        if addr >= self.size {
            return Err(BusError::Bus);
        }
        self.erase_subsector(addr)
    }
}

/// The erase-block view of the same chip, beside the 512-byte one, so
/// a flash filesystem and FAT can both be offered on one registration.
impl<B: SpiBus, CS: OutputPin> Flash for BlockNor<B, CS> {
    fn block_size(&self) -> u32 {
        self.nor.block_size()
    }
    fn block_count(&self) -> u32 {
        self.nor.block_count()
    }
    fn read(&mut self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), BusError> {
        Flash::read(&mut self.nor, block, off, buf)
    }
    fn program(&mut self, block: u32, off: u32, data: &[u8]) -> Result<(), BusError> {
        Flash::program(&mut self.nor, block, off, data)
    }
    fn erase(&mut self, block: u32) -> Result<(), BusError> {
        Flash::erase(&mut self.nor, block)
    }
}
