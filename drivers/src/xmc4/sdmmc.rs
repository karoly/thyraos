//! The XMC4700's SD/MMC host, a standard SDHCI-layout controller at
//! 0x4801_C000 driving the Relax Kit's microSD slot, as an [`SdHost`].
//! The card side (CMD8/ACMD41, the published RCA, the CSD) lives in
//! `crate::sd`; this file is the bus.
//!
//! Clocking (XMC4700 RM): fSDMMC is the USB clock: main PLL output
//! (fPLL = 288 MHz once `clocks::init` has run) divided by USBDIV+1 = 6
//! gives the 48 MHz base clock; the SDHCI divider then makes ~375 kHz
//! for identification and 24 MHz for data. 1-bit bus for now.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{SdDir, SdHost, SdResponse};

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

const BASE_HZ: u32 = 48_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// No card answered (empty slot, or it never left busy).
    Timeout,
    /// The controller latched an error status (value included).
    Host(u16),
    Data(u16),
    /// A transfer shape this host does not do (only single 512-byte blocks).
    Unsupported,
}

/// Only [`Error::Timeout`] is "never answered"; the host/data error
/// statuses all completed-and-failed, so they keep their Bus identity.
impl thyra_hal::BlockError for Error {
    fn is_timeout(&self) -> bool {
        matches!(self, Error::Timeout)
    }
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
fn set_divider(divider: u16) {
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

/// The Relax Kit's SD/MMC controller as a host.
pub struct Sdmmc;

impl SdHost for Sdmmc {
    type Error = Error;

    fn reset(&self) -> Result<(), Error> {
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
        set_divider(64); // 48 MHz / 128 = 375 kHz identification clock
        Ok(())
    }

    fn delay_ms(&self, ms: u32) {
        thyra_kernel::sched::sleep_ms(ms);
    }

    fn command(&self, idx: u8, arg: u32, resp: SdResponse) -> Result<u32, Error> {
        let (r, flags) = match resp {
            SdResponse::None => (RESP_NONE, 0),
            SdResponse::Short => (RESP_48, CMD_CRC_CHECK),
            SdResponse::ShortNoCrc => (RESP_48, 0),
            SdResponse::ShortBusy => (RESP_48_BUSY, CMD_CRC_CHECK),
            SdResponse::Long => (RESP_136, 0),
        };
        command(idx as u16, arg, r, flags)
    }

    /// SDHCI stores bits [127:8] of a 136-bit response in RESPONSE0..3,
    /// so everything sits 8 lower than the spec's field tables say;
    /// shift it back into spec layout.
    fn long_response(&self) -> [u32; 4] {
        let full = ((r32(RESPONSE0 + 12) as u128) << 96
            | (r32(RESPONSE0 + 8) as u128) << 64
            | (r32(RESPONSE0 + 4) as u128) << 32
            | r32(RESPONSE0) as u128)
            << 8;
        [(full >> 96) as u32, (full >> 64) as u32, (full >> 32) as u32, full as u32]
    }

    fn transfer(&self, idx: u8, arg: u32, dir: SdDir, buf: &mut [u8], block_len: usize) -> Result<u32, Error> {
        if buf.len() != 512 || block_len != 512 {
            return Err(Error::Unsupported);
        }
        w16(BLOCK_SIZE, 512);
        w16(BLOCK_COUNT, 1);
        w16(TRANSFER_MODE, if dir == SdDir::Read { 1 << 4 } else { 0 });
        let resp = command(idx as u16, arg, RESP_48, CMD_CRC_CHECK | CMD_DATA_PRESENT)?;
        match dir {
            SdDir::Read => {
                wait_norm(INT_BUF_READ_READY)?;
                for chunk in buf.chunks_exact_mut(4) {
                    chunk.copy_from_slice(&r32(DATA_BUFFER).to_le_bytes());
                }
            }
            SdDir::Write => {
                wait_norm(INT_BUF_WRITE_READY)?;
                for chunk in buf.chunks_exact(4) {
                    w32(DATA_BUFFER, u32::from_le_bytes(chunk.try_into().unwrap()));
                }
            }
        }
        wait_norm(INT_XFER_COMPLETE)?;
        Ok(resp)
    }

    /// The SDHCI divider is a power of two: the first that lands at or
    /// below `hz` (25 MHz asks give 24 MHz here).
    fn set_clock(&self, hz: u32) {
        let n = (BASE_HZ / (2 * hz.max(1))).max(1).next_power_of_two().min(128);
        set_divider(n as u16);
    }
}

/// Raw controller state for diagnostics: (PRESENT_STATE, INT_STATUS_NORM,
/// INT_STATUS_ERR, CLOCK_CTRL).
pub fn regs() -> (u32, u16, u16, u16) {
    (r32(BASE + 0x24), r16(INT_STATUS_NORM), r16(INT_STATUS_ERR), r16(CLOCK_CTRL))
}
