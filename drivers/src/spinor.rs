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

use thyra_hal::{BusError, OutputPin, SpiBus};

const CMD_RDID: u8 = 0x9F;
const CMD_READ: u8 = 0x03;
const CMD_RDSR: u8 = 0x05;
const CMD_WREN: u8 = 0x06;
const CMD_PP: u8 = 0x02;
const CMD_SSE_4K: u8 = 0x20;

const SR_WIP: u8 = 1 << 0;

pub const PAGE: usize = 256;
pub const SUBSECTOR: usize = 4096;

pub struct SpiNor<B: SpiBus, CS: OutputPin> {
    bus: B,
    cs: CS,
    /// Device size in bytes, from the JEDEC capacity byte.
    pub size: usize,
}

impl<B: SpiBus, CS: OutputPin> SpiNor<B, CS> {
    /// Probe the chip: reads the JEDEC id and sizes the device from
    /// its capacity byte (2^n). Returns the (manufacturer, type,
    /// capacity) triple alongside the driver, or None when the bus
    /// floats (0x00/0xFF in every position).
    pub fn probe(bus: B, mut cs: CS) -> Option<(Self, [u8; 3])> {
        cs.set_high();
        let mut nor = SpiNor { bus, cs, size: 0 };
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
        Some((nor, id))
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
