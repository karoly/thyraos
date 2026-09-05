//! The XMC4700's SD/MMC host: a standard SDHCI-layout controller at
//! 0x4801_C000, driving the Relax Kit's microSD slot. This implements
//! the SD-card flow (CMD8/ACMD41, the card publishes its own RCA),
//! which differs from the eMMC flow the STM32H7 driver speaks: same
//! `BlockDevice` on top, different silicon and different protocol
//! underneath, which is exactly the layering test.
//!
//! Clocking (XMC4700 RM): fSDMMC is the USB clock: main PLL output
//! (fPLL = 288 MHz once `clocks::init` has run) divided by USBDIV+1 = 6
//! gives the 48 MHz base clock; the SDHCI divider then makes ~375 kHz
//! for identification and 24 MHz for data. 1-bit bus for now.

use core::ptr::{read_volatile, write_volatile};

const BASE: usize = 0x4801_C000;
const BLOCK_SIZE: usize = BASE + 0x04; // u16
const BLOCK_COUNT: usize = BASE + 0x06; // u16
const ARGUMENT1: usize = BASE + 0x08;
const TRANSFER_MODE: usize = BASE + 0x0C; // u16
const COMMAND: usize = BASE + 0x0E; // u16
const RESPONSE0: usize = BASE + 0x10;
const DATA_BUFFER: usize = BASE + 0x20;
const POWER_CTRL: usize = BASE + 0x29; // u8
const CLOCK_CTRL: usize = BASE + 0x2C; // u16
const TIMEOUT_CTRL: usize = BASE + 0x2E; // u8
const SW_RESET: usize = BASE + 0x2F; // u8
const INT_STATUS_NORM: usize = BASE + 0x30; // u16
const INT_STATUS_ERR: usize = BASE + 0x32; // u16
const EN_INT_STATUS_NORM: usize = BASE + 0x34; // u16
const EN_INT_STATUS_ERR: usize = BASE + 0x36; // u16

// SCU plumbing (XMC4700 CMSIS header).
const SCU_CLKSET: usize = 0x5000_4604;
const SCU_USBCLKCR: usize = 0x5000_4618;
const SCU_PRCLR1: usize = 0x5000_4420;
const SCU_CGATCLR1: usize = 0x5000_4654;
const MMCI_BIT: u32 = 1 << 6;
const CLKSET_MMCCEN: u32 = 1 << 1;

const INT_CMD_COMPLETE: u16 = 1 << 0;
const INT_XFER_COMPLETE: u16 = 1 << 1;
const INT_BUF_WRITE_READY: u16 = 1 << 4;
const INT_BUF_READ_READY: u16 = 1 << 5;
const INT_ERROR: u16 = 1 << 15;

// COMMAND register response-type encodings.
const RESP_NONE: u16 = 0b00;
const RESP_136: u16 = 0b01;
const RESP_48: u16 = 0b10;
const RESP_48_BUSY: u16 = 0b11;
const CMD_CRC_CHECK: u16 = 1 << 3;
const CMD_DATA_PRESENT: u16 = 1 << 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// No card answered (empty slot, or it never left busy).
    Timeout,
    /// The controller latched an error status (value included).
    Host(u16),
    Data(u16),
}

fn r8(a: usize) -> u8 {
    unsafe { read_volatile(a as *const u8) }
}
fn w8(a: usize, v: u8) {
    unsafe { write_volatile(a as *mut u8, v) }
}
fn r16(a: usize) -> u16 {
    unsafe { read_volatile(a as *const u16) }
}
fn w16(a: usize, v: u16) {
    unsafe { write_volatile(a as *mut u16, v) }
}
fn r32(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
fn w32(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

/// Set the SD clock: SDHCI divider N gives 48 MHz / (2N) (N = 0 means
/// undivided).
fn set_clock(divider: u16) {
    w16(CLOCK_CTRL, 0);
    w16(CLOCK_CTRL, (divider << 8) | 1); // internal clock enable
    for _ in 0..100_000 {
        if r16(CLOCK_CTRL) & (1 << 1) != 0 {
            break; // stable
        }
    }
    w16(CLOCK_CTRL, (divider << 8) | 0b101); // + SD clock enable
}

fn command(idx: u16, arg: u32, resp: u16, flags: u16) -> Result<u32, Error> {
    w16(INT_STATUS_NORM, 0xFFFF); // clear (write-1-to-clear)
    w16(INT_STATUS_ERR, 0xFFFF);
    w32(ARGUMENT1, arg);
    w16(COMMAND, (idx << 8) | resp | flags);
    for _ in 0..1_000_000 {
        let st = r16(INT_STATUS_NORM);
        if st & INT_ERROR != 0 {
            let err = r16(INT_STATUS_ERR);
            w8(SW_RESET, 0x06); // reset CMD + DAT lines
            for _ in 0..100_000 {
                if r8(SW_RESET) == 0 {
                    break;
                }
            }
            return Err(Error::Host(err));
        }
        if st & INT_CMD_COMPLETE != 0 {
            return Ok(r32(RESPONSE0));
        }
    }
    Err(Error::Timeout)
}

pub struct SdCard {
    rca: u32,
    /// OCR bit 30 (CCS): block addressing (SDHC/SDXC).
    ccs: bool,
    cid: [u32; 4],
    capacity_blocks: u32,
}

/// Extract spec-numbered bit range [hi:lo] from a 136-bit response.
/// SDHCI stores bits [127:8] of CID/CSD in RESPONSE0..6, so everything
/// sits 8 lower than the SD spec's field tables say.
fn r2_bits(resp: &[u32; 4], hi: u32, lo: u32) -> u32 {
    let mut full: u128 = 0;
    for i in (0..4).rev() {
        full = (full << 32) | resp[i] as u128;
    }
    ((full >> (lo - 8)) & ((1u128 << (hi - lo + 1)) - 1)) as u32
}

impl SdCard {
    /// Power the slot and identify the card (CMD0/8/ACMD41/2/3/9/7).
    pub fn init() -> Result<SdCard, Error> {
        // fSDMMC = fPLL / 6 = 48 MHz, module clock + reset released.
        w32(SCU_USBCLKCR, (1 << 16) | 5); // USBSEL = main PLL, USBDIV = /6
        w32(SCU_CLKSET, CLKSET_MMCCEN);
        w32(SCU_CGATCLR1, MMCI_BIT);
        w32(SCU_PRCLR1, MMCI_BIT);

        w8(SW_RESET, 0x01); // reset all
        for _ in 0..100_000 {
            if r8(SW_RESET) == 0 {
                break;
            }
        }
        // Status bits only latch if enabled.
        w16(EN_INT_STATUS_NORM, 0xFFFF);
        w16(EN_INT_STATUS_ERR, 0xFFFF);
        w8(TIMEOUT_CTRL, 0x0E);
        w8(POWER_CTRL, (0b111 << 1) | 1); // 3.3 V, bus power on
        set_clock(64); // 48 MHz / 128 = 375 kHz identification clock
        thyra_kernel::sched::sleep_ms(2); // ≥ 74 clocks + ramp

        command(0, 0, RESP_NONE, 0)?; // GO_IDLE_STATE
        // CMD8: voltage check; v1 cards time out on it, which is fine.
        let v2 = matches!(command(8, 0x1AA, RESP_48, CMD_CRC_CHECK), Ok(r) if r & 0xFFF == 0x1AA);

        // ACMD41 until ready. HCS only means anything to v2 cards.
        // An empty slot makes every command a slow poll-out, so this
        // loop must fail fast: the spec allows the card 1 s to leave
        // busy, and ~100 rounds of two commands each covers that.
        let hcs = if v2 { 1 << 30 } else { 0 };
        let mut ocr = 0;
        for _ in 0..100 {
            command(55, 0, RESP_48, CMD_CRC_CHECK)?; // APP_CMD
            ocr = command(41, hcs | 0x0030_0000, RESP_48, 0)?; // no CRC on R3
            if ocr & (1 << 31) != 0 {
                break;
            }
            thyra_kernel::sched::sleep_ms(5);
        }
        if ocr & (1 << 31) == 0 {
            return Err(Error::Timeout);
        }
        let ccs = ocr & (1 << 30) != 0;

        command(2, 0, RESP_136, 0)?; // ALL_SEND_CID
        let cid = [r32(RESPONSE0), r32(RESPONSE0 + 4), r32(RESPONSE0 + 8), r32(RESPONSE0 + 12)];
        // SD cards PUBLISH their RCA (unlike eMMC, where the host picks).
        let r6 = command(3, 0, RESP_48, CMD_CRC_CHECK)?;
        let rca = r6 >> 16;

        // CSD (still in standby state) for the capacity.
        command(9, rca << 16, RESP_136, 0)?;
        let csd = [r32(RESPONSE0), r32(RESPONSE0 + 4), r32(RESPONSE0 + 8), r32(RESPONSE0 + 12)];
        let capacity_blocks = match r2_bits(&csd, 127, 126) {
            // CSD v2 (SDHC/SDXC): (C_SIZE + 1) * 512 KiB.
            1 => (r2_bits(&csd, 69, 48) + 1) * 1024,
            // CSD v1: (C_SIZE+1) * 2^(C_SIZE_MULT+2) * 2^READ_BL_LEN bytes.
            _ => {
                let c_size = r2_bits(&csd, 73, 62);
                let mult = 1u32 << (r2_bits(&csd, 49, 47) + 2);
                let bl = 1u32 << r2_bits(&csd, 83, 80);
                (c_size + 1) * mult * (bl / 512).max(1)
            }
        };

        command(7, rca << 16, RESP_48_BUSY, CMD_CRC_CHECK)?; // select

        set_clock(1); // 48 MHz / 2 = 24 MHz data clock
        command(16, 512, RESP_48, CMD_CRC_CHECK)?; // SET_BLOCKLEN

        Ok(SdCard { rca, ccs, cid, capacity_blocks })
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

    /// Product name from the CID (5 ASCII characters).
    pub fn name(&self) -> [u8; 5] {
        let mut n = [b' '; 5];
        for (i, c) in n.iter_mut().enumerate() {
            *c = r2_bits(&self.cid, 103 - i as u32 * 8, 96 - i as u32 * 8) as u8;
        }
        n
    }

    fn addr(&self, lba: u32) -> u32 {
        if self.ccs { lba } else { lba * 512 }
    }

    pub fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), Error> {
        w16(BLOCK_SIZE, 512);
        w16(BLOCK_COUNT, 1);
        w16(TRANSFER_MODE, 1 << 4); // read direction
        command(17, self.addr(lba), RESP_48, CMD_CRC_CHECK | CMD_DATA_PRESENT)?;
        wait_norm(INT_BUF_READ_READY)?;
        for chunk in buf.chunks_exact_mut(4) {
            chunk.copy_from_slice(&r32(DATA_BUFFER).to_le_bytes());
        }
        wait_norm(INT_XFER_COMPLETE)
    }

    pub fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), Error> {
        w16(BLOCK_SIZE, 512);
        w16(BLOCK_COUNT, 1);
        w16(TRANSFER_MODE, 0); // write direction
        command(24, self.addr(lba), RESP_48, CMD_CRC_CHECK | CMD_DATA_PRESENT)?;
        wait_norm(INT_BUF_WRITE_READY)?;
        for chunk in buf.chunks_exact(4) {
            w32(DATA_BUFFER, u32::from_le_bytes(chunk.try_into().unwrap()));
        }
        wait_norm(INT_XFER_COMPLETE)
    }
}

/// Raw controller state for diagnostics: (PRESENT_STATE, INT_STATUS_NORM,
/// INT_STATUS_ERR, CLOCK_CTRL).
pub fn regs() -> (u32, u16, u16, u16) {
    (r32(BASE + 0x24), r16(INT_STATUS_NORM), r16(INT_STATUS_ERR), r16(CLOCK_CTRL))
}

fn wait_norm(mask: u16) -> Result<(), Error> {
    for _ in 0..2_000_000 {
        let st = r16(INT_STATUS_NORM);
        if st & INT_ERROR != 0 {
            let err = r16(INT_STATUS_ERR);
            w16(INT_STATUS_ERR, 0xFFFF);
            w8(SW_RESET, 0x06);
            return Err(Error::Data(err));
        }
        if st & mask != 0 {
            w16(INT_STATUS_NORM, mask); // clear just this bit
            return Ok(());
        }
    }
    Err(Error::Timeout)
}

/// Only [`Error::Timeout`] is "never answered"; the host/data error
/// statuses all completed-and-failed, so they keep their Bus identity.
impl thyra_hal::BlockError for Error {
    fn is_timeout(&self) -> bool {
        matches!(self, Error::Timeout)
    }
}

impl thyra_hal::BlockDevice for SdCard {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
        SdCard::read_block(self, lba, buf).map_err(thyra_hal::to_bus_error)
    }

    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
        SdCard::write_block(self, lba, buf).map_err(thyra_hal::to_bus_error)
    }

    fn blocks(&mut self) -> u32 {
        self.capacity_blocks()
    }
}
