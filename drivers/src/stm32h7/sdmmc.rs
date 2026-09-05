//! SDMMC1 host driver, aimed at the DISCO's soldered 4 GB eMMC: CMD1
//! init (the MMC path, not SD's ACMD41), CID/EXT_CSD identification and
//! polled single-block reads. 1-bit bus for now; width switching via
//! CMD6 is a follow-up, not a blocker for proving the silicon.
//!
//! This is the H7's SDMMC v2 IP: data commands set CMD.CMDTRANS and the
//! data path starts on the response, so DCTRL.DTEN stays clear. Kernel
//! clock: pll1_q at 100 MHz (D1CCIPR reset mux), divided here to
//! 400 kHz for identification and 25 MHz for data.

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const SDMMC1: usize = 0x5200_7000;
const POWER: usize = SDMMC1 + 0x00;
const CLKCR: usize = SDMMC1 + 0x04;
const ARG: usize = SDMMC1 + 0x08;
const CMD: usize = SDMMC1 + 0x0C;
const RESP1: usize = SDMMC1 + 0x14;
const RESP2: usize = SDMMC1 + 0x18;
const RESP3: usize = SDMMC1 + 0x1C;
const RESP4: usize = SDMMC1 + 0x20;
const DTIMER: usize = SDMMC1 + 0x24;
const DLEN: usize = SDMMC1 + 0x28;
const DCTRL: usize = SDMMC1 + 0x2C;
const STA: usize = SDMMC1 + 0x34;
const ICR: usize = SDMMC1 + 0x38;
const FIFO: usize = SDMMC1 + 0x80;

const KER_HZ: u32 = 100_000_000;

const CMD_CMDTRANS: u32 = 1 << 6;
const CMD_CPSMEN: u32 = 1 << 12;
const RESP_NONE: u32 = 0b00 << 8;
const RESP_SHORT: u32 = 0b01 << 8;
const RESP_SHORT_NOCRC: u32 = 0b10 << 8;
const RESP_LONG: u32 = 0b11 << 8;

const STA_CCRCFAIL: u32 = 1 << 0;
const STA_DCRCFAIL: u32 = 1 << 1;
const STA_CTIMEOUT: u32 = 1 << 2;
const STA_DTIMEOUT: u32 = 1 << 3;
const STA_TXUNDERR: u32 = 1 << 4;
const STA_CMDREND: u32 = 1 << 6;
const STA_CMDSENT: u32 = 1 << 7;
const STA_DATAEND: u32 = 1 << 8;
const STA_TXFIFOHE: u32 = 1 << 14;
const STA_RXFIFOHF: u32 = 1 << 15;
const STA_RXFIFOE: u32 = 1 << 19;
const STA_BUSYD0: u32 = 1 << 20;
const STA_DPSMACT: u32 = 1 << 12;
const STA_CPSMACT: u32 = 1 << 13;

const CLKCR_HWFC_EN: u32 = 1 << 17;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// No response at all: no device, or it never left busy.
    Timeout,
    Crc,
    /// The data path reported an error; the STA snapshot says which.
    Data(u32),
    /// The data path did nothing at all within the poll budget.
    Stalled(u32),
}

pub struct Emmc {
    rca: u32,
    /// OCR bit 30: the device is sector-addressed (every card > 2 GB).
    sector_mode: bool,
    /// The raw 128-bit CID from identification (see [`decode_cid`]).
    cid: [u32; 4],
}

fn reg(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}

fn set(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

/// Divide the 100 MHz kernel clock to `hz` (CLKCR divides by 2×CLKDIV).
/// Hardware flow control stays on: this driver polls the FIFO from a
/// preemptible thread, and HWFC pauses CK instead of overrunning when
/// the drain falls behind for a scheduling slice.
fn clkdiv(hz: u32) -> u32 {
    KER_HZ.div_ceil(2 * hz) | CLKCR_HWFC_EN
}

/// Both state machines idle. Starting a transfer (or touching DCTRL)
/// while the previous one is still winding down is forbidden by the RM
/// and wedges the DPSM in a way only an IP reset clears. The failure
/// appears only after a sustained soak.
fn wait_idle() -> Result<(), Error> {
    for _ in 0..1_000_000 {
        if reg(STA) & (STA_DPSMACT | STA_CPSMACT) == 0 {
            return Ok(());
        }
    }
    Err(Error::Stalled(reg(STA)))
}

fn command(idx: u32, arg: u32, resp: u32, data: bool) -> Result<u32, Error> {
    set(ICR, 0xFFFF_FFFF);
    set(ARG, arg);
    let mut cmd = idx | resp | CMD_CPSMEN;
    if data {
        cmd |= CMD_CMDTRANS;
    }
    set(CMD, cmd);
    let wanted = if resp == RESP_NONE { STA_CMDSENT } else { STA_CMDREND };
    for _ in 0..2_000_000 {
        let sta = reg(STA);
        if sta & STA_CTIMEOUT != 0 {
            return Err(Error::Timeout);
        }
        // R3 has no CRC by design; WAITRESP=short-no-CRC surfaces no
        // CCRCFAIL, but guard the checked responses.
        if sta & STA_CCRCFAIL != 0 {
            return Err(Error::Crc);
        }
        if sta & wanted != 0 {
            return Ok(reg(RESP1));
        }
    }
    Err(Error::Timeout)
}

impl Emmc {
    /// Power the bus, identify the device (CMD0/1/2/3), select it and
    /// set 512-byte blocks. The CID read on the way stays with the
    /// handle ([`Emmc::cid`]).
    pub fn init() -> Result<Emmc, Error> {
        rcc::enable(rcc::AHB3ENR, 16); // SDMMC1EN
        // Fresh IP state every init: a transfer wedged by a past error
        // leaves DPSMACT stuck, and only a block reset clears it.
        rcc::reset(rcc::AHB3RSTR, 16);
        // Identification speed, 1-bit bus, power on.
        set(CLKCR, clkdiv(400_000));
        set(POWER, 0b11);
        thyra_kernel::sched::sleep_ms(2); // ≥ 74 bus clocks at 400 kHz

        command(0, 0, RESP_NONE, false)?; // GO_IDLE_STATE
        // CMD1 until the device leaves busy (OCR bit 31). Sector-mode
        // capable hosts announce it in bit 30.
        let mut ocr = 0;
        for _ in 0..1000 {
            ocr = command(1, 0x40FF_8080, RESP_SHORT_NOCRC, false)?;
            if ocr & (1 << 31) != 0 {
                break;
            }
            thyra_kernel::sched::sleep_ms(1);
        }
        if ocr & (1 << 31) == 0 {
            return Err(Error::Timeout);
        }
        let sector_mode = ocr & (1 << 30) != 0;

        command(2, 0, RESP_LONG, false)?; // ALL_SEND_CID
        let cid = [reg(RESP1), reg(RESP2), reg(RESP3), reg(RESP4)];
        let rca: u32 = 1;
        command(3, rca << 16, RESP_SHORT, false)?; // SET_RELATIVE_ADDR
        command(7, rca << 16, RESP_SHORT, false)?; // SELECT_CARD

        // Data speed now that identification is done.
        set(CLKCR, clkdiv(25_000_000));
        command(16, 512, RESP_SHORT, false)?; // SET_BLOCKLEN

        Ok(Emmc { rca, sector_mode, cid })
    }

    /// The raw 128-bit CID from identification.
    pub fn cid(&self) -> [u32; 4] {
        self.cid
    }

    /// The 512-byte EXT_CSD register block (CMD8 with a data phase).
    pub fn read_ext_csd(&mut self, buf: &mut [u8; 512]) -> Result<(), Error> {
        self.read_transfer(8, 0, buf)
    }

    /// Capacity in 512-byte blocks (EXT_CSD's SEC_COUNT, bytes
    /// 212..216, little-endian per JESD84).
    pub fn capacity_blocks(&mut self) -> Result<u32, Error> {
        let mut ext = [0u8; 512];
        self.read_ext_csd(&mut ext)?;
        Ok(u32::from_le_bytes([ext[212], ext[213], ext[214], ext[215]]))
    }

    /// One 512-byte data block. `lba` is a block number in sector mode
    /// (any modern eMMC), a byte address otherwise.
    pub fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), Error> {
        let arg = if self.sector_mode { lba } else { lba * 512 };
        self.read_transfer(17, arg, buf) // READ_SINGLE_BLOCK
    }

    /// Write one 512-byte block (CMD24), then wait for the device to
    /// finish programming (DAT0 goes busy after the transfer; returning
    /// early would fail the next command instead of this one).
    pub fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), Error> {
        let arg = if self.sector_mode { lba } else { lba * 512 };
        wait_idle()?;
        set(DTIMER, 25_000_000);
        set(DLEN, 512);
        set(DCTRL, 9 << 4); // DTDIR=write, 512-byte blocks; DTEN stays 0
        command(24, arg, RESP_SHORT, true)?; // WRITE_BLOCK
        let words = buf.as_ptr();
        let mut w = 0usize;
        for _ in 0..4_000_000 {
            let sta = reg(STA);
            if sta & (STA_DCRCFAIL | STA_DTIMEOUT | STA_TXUNDERR) != 0 {
                return Err(Error::Data(sta));
            }
            if w < 128 && sta & STA_TXFIFOHE != 0 {
                for _ in 0..8 {
                    if w < 128 {
                        let word = unsafe {
                            words.add(w * 4).cast::<u32>().read_unaligned()
                        };
                        set(FIFO, word);
                        w += 1;
                    }
                }
                continue;
            }
            if sta & STA_DATAEND != 0 && w == 128 {
                // Programming: DAT0 low means busy.
                for _ in 0..4_000_000 {
                    if reg(STA) & STA_BUSYD0 == 0 {
                        return Ok(());
                    }
                }
                return Err(Error::Stalled(reg(STA)));
            }
        }
        Err(Error::Stalled(reg(STA)))
    }

    pub fn rca(&self) -> u32 {
        self.rca
    }

    /// The card's R1 status (CMD13): state machine + error bits.
    pub fn card_status(&mut self) -> Result<u32, Error> {
        command(13, self.rca << 16, RESP_SHORT, false)
    }

    /// Drop the data clock (diagnostics: a transfer that works slow but
    /// not fast is a clocking/signal problem, not a protocol one).
    pub fn set_data_hz(&mut self, hz: u32) {
        set(CLKCR, clkdiv(hz));
    }

    /// One raw CMD17 with staged reporting for `sddiag`: returns
    /// (resp1, sta snapshots over ~2 s, dcount, words read).
    pub fn diag_read(&mut self, lba: u32) -> (u32, [u32; 4], u32, u32) {
        let arg = if self.sector_mode { lba } else { lba * 512 };
        set(DTIMER, 25_000_000);
        set(DLEN, 512);
        set(DCTRL, (1 << 1) | (9 << 4));
        let resp = command(17, arg, RESP_SHORT, true).unwrap_or(0xDEAD_0000);
        let mut snaps = [0u32; 4];
        let mut words = 0u32;
        for snap in snaps.iter_mut() {
            for _ in 0..1_000_000 {
                if reg(STA) & (STA_RXFIFOHF | STA_RXFIFOE) == STA_RXFIFOHF {
                    let _ = reg(FIFO);
                    words += 1;
                }
            }
            *snap = reg(STA);
        }
        (resp, snaps, reg(SDMMC1 + 0x30), words) // 0x30 = DCOUNT
    }

    /// CMD12 STOP_TRANSMISSION: the unwedge attempt.
    pub fn stop_transmission(&mut self) -> Result<u32, Error> {
        command(12, 0, RESP_SHORT, false)
    }

    /// Reset the host's data path state machine (DCTRL FIFORST + a
    /// fresh DPSM setup happens on the next transfer anyway).
    pub fn host_data_reset(&mut self) {
        // Clear every latched flag; DPSM idles once DTEN-less config is
        // rewritten by the next transfer.
        set(ICR, 0xFFFF_FFFF);
        set(DCTRL, 1 << 13); // FIFORST
    }

    pub fn sector_mode(&self) -> bool {
        self.sector_mode
    }

    fn read_transfer(&mut self, idx: u32, arg: u32, buf: &mut [u8; 512]) -> Result<(), Error> {
        wait_idle()?;
        set(DTIMER, 25_000_000); // 1 s at the data clock
        set(DLEN, 512);
        set(DCTRL, (1 << 1) | (9 << 4)); // DTDIR=read, 512-byte blocks; DTEN stays 0
        command(idx, arg, RESP_SHORT, true)?;
        let words = buf.as_mut_ptr() as *mut u32; // [u8; 512] is 4-aligned enough via copy
        let mut w = 0usize;
        for _ in 0..4_000_000 {
            let sta = reg(STA);
            if sta & (STA_DCRCFAIL | STA_DTIMEOUT) != 0 {
                return Err(Error::Data(sta));
            }
            if sta & STA_RXFIFOHF != 0 {
                for _ in 0..8 {
                    if w < 128 {
                        unsafe { write_unaligned_word(words, w, reg(FIFO)) };
                        w += 1;
                    }
                }
                continue;
            }
            if sta & STA_DATAEND != 0 {
                while reg(STA) & STA_RXFIFOE == 0 && w < 128 {
                    unsafe { write_unaligned_word(words, w, reg(FIFO)) };
                    w += 1;
                }
                if w == 128 {
                    return Ok(());
                }
                return Err(Error::Data(reg(STA)));
            }
        }
        Err(Error::Stalled(reg(STA)))
    }
}

/// The buffer arrives as `[u8; 512]`, which only guarantees byte
/// alignment; store FIFO words without assuming more.
unsafe fn write_unaligned_word(base: *mut u32, index: usize, value: u32) {
    (base as *mut u8).add(index * 4).cast::<u32>().write_unaligned(value)
}

/// Only [`Error::Timeout`] is "never completed"; the CRC/data/stalled
/// cases all happened and failed, so they must not read as a timeout.
impl thyra_hal::BlockError for Error {
    fn is_timeout(&self) -> bool {
        matches!(self, Error::Timeout)
    }
}

impl thyra_hal::BlockDevice for Emmc {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
        Emmc::read_block(self, lba, buf).map_err(thyra_hal::to_bus_error)
    }

    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
        Emmc::write_block(self, lba, buf).map_err(thyra_hal::to_bus_error)
    }

    fn blocks(&mut self) -> u32 {
        self.capacity_blocks().unwrap_or(0)
    }
}

/// Decode the interesting CID fields: (manufacturer id, product name,
/// serial). eMMC layout (JESD84): MID [127:120], PNM [103:56],
/// PSN [47:16]; the words hold CID[127:96], [95:64], [63:32], [31:0].
pub fn decode_cid(cid: &[u32; 4]) -> (u8, [u8; 6], u32) {
    let mid = (cid[0] >> 24) as u8;
    let name = [
        cid[0] as u8,         // [103:96]
        (cid[1] >> 24) as u8, // [95:88]
        (cid[1] >> 16) as u8,
        (cid[1] >> 8) as u8,
        cid[1] as u8,
        (cid[2] >> 24) as u8, // [63:56]
    ];
    let psn = (cid[2] & 0xFFFF) << 16 | (cid[3] >> 16);
    (mid, name, psn)
}
