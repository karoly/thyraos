//! Cards above any [`SdHost`]: the eMMC and SD identification flows,
//! block reads and writes, and (in [`sdio`]) the SDIO function
//! protocol. Written once; the STM32H7's SDMMC, the XMC4700's SDHCI
//! and the i.MX7's uSDHC each supply only their bus mechanics.
//!
//! The three identification flows really are three protocols (eMMC's
//! CMD1 with a host-assigned address, SD's CMD8 and ACMD41 with a
//! published address and a CSD, SDIO's CMD5 with a CIS walk), so each
//! is its own function here rather than one with three modes.

pub mod sdio;

#[cfg(test)]
pub(crate) mod scripted;
#[cfg(test)]
mod tests;

use thyra_hal::{to_bus_error, BlockDevice, BlockError, BusError, SdDir, SdHost, SdResponse};

/// A card's error: the host's own, or a protocol-level refusal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CardError<E> {
    Host(E),
    /// The card never left busy within the second the spec allows.
    NotReady,
}

impl<E: BlockError> BlockError for CardError<E> {
    fn is_timeout(&self) -> bool {
        match self {
            CardError::Host(e) => e.is_timeout(),
            CardError::NotReady => true,
        }
    }
}

impl<E> From<E> for CardError<E> {
    fn from(e: E) -> Self {
        CardError::Host(e)
    }
}

const ID_HZ: u32 = 400_000;
const DATA_HZ: u32 = 25_000_000;

/// Spec-numbered field `[hi:lo]` of a 136-bit response in spec layout.
pub fn bits(resp: &[u32; 4], hi: u32, lo: u32) -> u32 {
    let mut full: u128 = 0;
    for w in resp {
        full = (full << 32) | *w as u128;
    }
    ((full >> lo) & ((1u128 << (hi - lo + 1)) - 1)) as u32
}

/// Decode an eMMC CID's interesting fields: (manufacturer id, product
/// name, serial). JESD84: MID [127:120], PNM [103:56], PSN [47:16].
pub fn decode_cid(cid: &[u32; 4]) -> (u8, [u8; 6], u32) {
    let mid = bits(cid, 127, 120) as u8;
    let mut name = [0u8; 6];
    for (i, c) in name.iter_mut().enumerate() {
        *c = bits(cid, 103 - 8 * i as u32, 96 - 8 * i as u32) as u8;
    }
    (mid, name, bits(cid, 47, 16))
}

/// An eMMC device: CMD1 identification, the host assigns the address.
pub struct Emmc<H: SdHost> {
    host: H,
    rca: u32,
    /// OCR bit 30: sector-addressed (every device over 2 GB).
    sector_mode: bool,
    cid: [u32; 4],
}

impl<H: SdHost> Emmc<H> {
    /// Power the bus, identify the device (CMD0/1/2/3), select it, move
    /// to the data clock and set 512-byte blocks.
    pub fn identify(host: H) -> Result<Self, CardError<H::Error>> {
        host.reset()?;
        host.delay_ms(2); // at least 74 bus clocks at 400 kHz
        host.command(0, 0, SdResponse::None)?; // GO_IDLE_STATE
        // CMD1 until the device leaves busy (OCR bit 31). Sector-mode
        // capable hosts announce it in bit 30.
        let mut ocr = 0;
        for _ in 0..1000 {
            ocr = host.command(1, 0x40FF_8080, SdResponse::ShortNoCrc)?;
            if ocr & (1 << 31) != 0 {
                break;
            }
            host.delay_ms(1);
        }
        if ocr & (1 << 31) == 0 {
            return Err(CardError::NotReady);
        }
        let sector_mode = ocr & (1 << 30) != 0;
        host.command(2, 0, SdResponse::Long)?; // ALL_SEND_CID
        let cid = host.long_response();
        let rca: u32 = 1;
        host.command(3, rca << 16, SdResponse::Short)?; // SET_RELATIVE_ADDR
        host.command(7, rca << 16, SdResponse::Short)?; // SELECT_CARD
        host.set_clock(DATA_HZ);
        host.command(16, 512, SdResponse::Short)?; // SET_BLOCKLEN
        Ok(Self { host, rca, sector_mode, cid })
    }

    /// The host underneath, for diagnostics that poke it directly.
    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn cid(&self) -> [u32; 4] {
        self.cid
    }

    pub fn rca(&self) -> u32 {
        self.rca
    }

    pub fn sector_mode(&self) -> bool {
        self.sector_mode
    }

    fn arg(&self, lba: u32) -> u32 {
        if self.sector_mode { lba } else { lba * 512 }
    }

    /// The 512-byte EXT_CSD register block (CMD8 with a data phase).
    pub fn read_ext_csd(&mut self, buf: &mut [u8; 512]) -> Result<(), CardError<H::Error>> {
        self.host.transfer(8, 0, SdDir::Read, buf, 512)?;
        Ok(())
    }

    /// Capacity in 512-byte blocks (EXT_CSD's SEC_COUNT, bytes
    /// 212..216, little-endian per JESD84).
    pub fn capacity_blocks(&mut self) -> Result<u32, CardError<H::Error>> {
        let mut ext = [0u8; 512];
        self.read_ext_csd(&mut ext)?;
        Ok(u32::from_le_bytes([ext[212], ext[213], ext[214], ext[215]]))
    }

    pub fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), CardError<H::Error>> {
        self.host.transfer(17, self.arg(lba), SdDir::Read, buf, 512)?; // READ_SINGLE_BLOCK
        Ok(())
    }

    pub fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), CardError<H::Error>> {
        let mut data = *buf;
        self.host.transfer(24, self.arg(lba), SdDir::Write, &mut data, 512)?; // WRITE_BLOCK
        Ok(())
    }

    /// The card's R1 status (CMD13): state machine + error bits.
    pub fn card_status(&mut self) -> Result<u32, CardError<H::Error>> {
        Ok(self.host.command(13, self.rca << 16, SdResponse::Short)?)
    }
}

impl<H: SdHost> BlockDevice for Emmc<H> {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError> {
        Emmc::read_block(self, lba, buf).map_err(to_bus_error)
    }
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError> {
        Emmc::write_block(self, lba, buf).map_err(to_bus_error)
    }
    fn blocks(&mut self) -> u32 {
        self.capacity_blocks().unwrap_or(0)
    }
}

/// An SD card: CMD8 and ACMD41 identification, the card publishes its
/// address, the CSD says how big it is.
pub struct SdCard<H: SdHost> {
    host: H,
    rca: u32,
    /// OCR bit 30 (CCS): block addressing (SDHC/SDXC).
    ccs: bool,
    cid: [u32; 4],
    capacity_blocks: u32,
}

impl<H: SdHost> SdCard<H> {
    /// Power the slot and identify the card (CMD0/8/ACMD41/2/3/9/7).
    pub fn identify(host: H) -> Result<Self, CardError<H::Error>> {
        host.reset()?;
        host.delay_ms(2); // at least 74 clocks plus power ramp
        host.command(0, 0, SdResponse::None)?; // GO_IDLE_STATE
        // CMD8: voltage check; v1 cards time out on it, which is fine.
        let v2 = matches!(host.command(8, 0x1AA, SdResponse::Short), Ok(r) if r & 0xFFF == 0x1AA);
        // ACMD41 until ready. HCS only means anything to v2 cards. An
        // empty slot makes every command a slow poll-out, so this loop
        // must fail fast: the spec allows the card 1 s to leave busy,
        // and ~100 rounds of two commands each covers that.
        let hcs = if v2 { 1 << 30 } else { 0 };
        let mut ocr = 0;
        for _ in 0..100 {
            host.command(55, 0, SdResponse::Short)?; // APP_CMD
            ocr = host.command(41, hcs | 0x0030_0000, SdResponse::ShortNoCrc)?;
            if ocr & (1 << 31) != 0 {
                break;
            }
            host.delay_ms(5);
        }
        if ocr & (1 << 31) == 0 {
            return Err(CardError::NotReady);
        }
        let ccs = ocr & (1 << 30) != 0;
        host.command(2, 0, SdResponse::Long)?; // ALL_SEND_CID
        let cid = host.long_response();
        // SD cards PUBLISH their RCA (unlike eMMC, where the host picks).
        let r6 = host.command(3, 0, SdResponse::Short)?;
        let rca = r6 >> 16;
        // CSD (still in standby state) for the capacity.
        host.command(9, rca << 16, SdResponse::Long)?;
        let csd = host.long_response();
        let capacity_blocks = match bits(&csd, 127, 126) {
            // CSD v2 (SDHC/SDXC): (C_SIZE + 1) * 512 KiB.
            1 => (bits(&csd, 69, 48) + 1) * 1024,
            // CSD v1: (C_SIZE+1) * 2^(C_SIZE_MULT+2) * 2^READ_BL_LEN bytes.
            _ => {
                let c_size = bits(&csd, 73, 62);
                let mult = 1u32 << (bits(&csd, 49, 47) + 2);
                let bl = 1u32 << bits(&csd, 83, 80);
                (c_size + 1) * mult * (bl / 512).max(1)
            }
        };
        host.command(7, rca << 16, SdResponse::ShortBusy)?; // select
        host.set_clock(DATA_HZ);
        host.command(16, 512, SdResponse::Short)?; // SET_BLOCKLEN
        Ok(Self { host, rca, ccs, cid, capacity_blocks })
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn rca(&self) -> u32 {
        self.rca
    }

    pub fn block_addressed(&self) -> bool {
        self.ccs
    }

    pub fn capacity_blocks(&self) -> u32 {
        self.capacity_blocks
    }

    /// Product name from the CID (5 ASCII characters, PNM [103:64]).
    pub fn name(&self) -> [u8; 5] {
        let mut n = [b' '; 5];
        for (i, c) in n.iter_mut().enumerate() {
            *c = bits(&self.cid, 103 - 8 * i as u32, 96 - 8 * i as u32) as u8;
        }
        n
    }

    fn arg(&self, lba: u32) -> u32 {
        if self.ccs { lba } else { lba * 512 }
    }

    pub fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), CardError<H::Error>> {
        self.host.transfer(17, self.arg(lba), SdDir::Read, buf, 512)?;
        Ok(())
    }

    pub fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), CardError<H::Error>> {
        let mut data = *buf;
        self.host.transfer(24, self.arg(lba), SdDir::Write, &mut data, 512)?;
        Ok(())
    }
}

impl<H: SdHost> BlockDevice for SdCard<H> {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError> {
        SdCard::read_block(self, lba, buf).map_err(to_bus_error)
    }
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError> {
        SdCard::write_block(self, lba, buf).map_err(to_bus_error)
    }
    fn blocks(&mut self) -> u32 {
        self.capacity_blocks
    }
}

#[allow(dead_code)]
const _: u32 = ID_HZ; // the host's `reset` owns this rate; named here for the record
