//! SDMMC1 host adapter: the STM32H7's SDMMC v2 IP as an [`SdHost`],
//! for the DISCO's soldered eMMC. The card protocol (CMD1 identification,
//! CID and EXT_CSD, block reads and writes) lives in `crate::sd`; this
//! file is the bus: command and data state machines, the FIFO, the
//! clock divider, and the diagnostics `sddiag` pokes.
//!
//! Data commands set CMD.CMDTRANS and the data path starts on the
//! response, so DCTRL.DTEN stays clear. Kernel clock: pll1_q at 100 MHz
//! (D1CCIPR reset mux), divided here to 400 kHz for identification and
//! 25 MHz for data. 1-bit bus; width switching via CMD6 is a follow-up.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{SdDir, SdHost, SdResponse};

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
    /// A transfer shape this host does not do (only single 512-byte blocks).
    Unsupported,
}

/// Only [`Error::Timeout`] is "never completed"; the CRC/data/stalled
/// cases all happened and failed, so they must not read as a timeout.
impl thyra_hal::BlockError for Error {
    fn is_timeout(&self) -> bool {
        matches!(self, Error::Timeout)
    }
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

/// The buffer arrives as `[u8; 512]`, which only guarantees byte
/// alignment; store FIFO words without assuming more.
unsafe fn write_unaligned_word(base: *mut u32, index: usize, value: u32) {
    (base as *mut u8).add(index * 4).cast::<u32>().write_unaligned(value)
}

fn read_512(idx: u32, arg: u32, buf: &mut [u8]) -> Result<u32, Error> {
    wait_idle()?;
    set(DTIMER, 25_000_000); // 1 s at the data clock
    set(DLEN, 512);
    set(DCTRL, (1 << 1) | (9 << 4)); // DTDIR=read, 512-byte blocks; DTEN stays 0
    let resp = command(idx, arg, RESP_SHORT, true)?;
    let words = buf.as_mut_ptr() as *mut u32;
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
                return Ok(resp);
            }
            return Err(Error::Data(reg(STA)));
        }
    }
    Err(Error::Stalled(reg(STA)))
}

/// Write one block, then wait for the device to finish programming
/// (DAT0 goes busy after the transfer; returning early would fail the
/// next command instead of this one).
fn write_512(idx: u32, arg: u32, buf: &[u8]) -> Result<u32, Error> {
    wait_idle()?;
    set(DTIMER, 25_000_000);
    set(DLEN, 512);
    set(DCTRL, 9 << 4); // DTDIR=write, 512-byte blocks; DTEN stays 0
    let resp = command(idx, arg, RESP_SHORT, true)?;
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
                    let word = unsafe { words.add(w * 4).cast::<u32>().read_unaligned() };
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
                    return Ok(resp);
                }
            }
            return Err(Error::Stalled(reg(STA)));
        }
    }
    Err(Error::Stalled(reg(STA)))
}

/// The SDMMC1 instance as a host.
pub struct Sdmmc1;

impl SdHost for Sdmmc1 {
    type Error = Error;

    fn reset(&self) -> Result<(), Error> {
        rcc::enable(rcc::AHB3ENR, 16); // SDMMC1EN
        // Fresh IP state every init: a transfer wedged by a past error
        // leaves DPSMACT stuck, and only a block reset clears it.
        rcc::reset(rcc::AHB3RSTR, 16);
        // Identification speed, 1-bit bus, power on.
        set(CLKCR, clkdiv(400_000));
        set(POWER, 0b11);
        Ok(())
    }

    fn delay_ms(&self, ms: u32) {
        thyra_kernel::sched::sleep_ms(ms);
    }

    fn command(&self, idx: u8, arg: u32, resp: SdResponse) -> Result<u32, Error> {
        let r = match resp {
            SdResponse::None => RESP_NONE,
            // Busy is observed on DAT0 by the data path, not the CPSM.
            SdResponse::Short | SdResponse::ShortBusy => RESP_SHORT,
            SdResponse::ShortNoCrc => RESP_SHORT_NOCRC,
            SdResponse::Long => RESP_LONG,
        };
        command(idx as u32, arg, r, false)
    }

    /// RESP1..4 already hold bits 127..96 down to 31..0.
    fn long_response(&self) -> [u32; 4] {
        [reg(RESP1), reg(RESP2), reg(RESP3), reg(RESP4)]
    }

    fn transfer(&self, idx: u8, arg: u32, dir: SdDir, buf: &mut [u8], block_len: usize) -> Result<u32, Error> {
        if buf.len() != 512 || block_len != 512 {
            return Err(Error::Unsupported);
        }
        match dir {
            SdDir::Read => read_512(idx as u32, arg, buf),
            SdDir::Write => write_512(idx as u32, arg, buf),
        }
    }

    fn set_clock(&self, hz: u32) {
        set(CLKCR, clkdiv(hz));
    }
}

impl Sdmmc1 {
    /// Drop the data clock (diagnostics: a transfer that works slow but
    /// not fast is a clocking/signal problem, not a protocol one).
    pub fn set_data_hz(&self, hz: u32) {
        set(CLKCR, clkdiv(hz));
    }

    /// One raw CMD17 with staged reporting for `sddiag`: returns
    /// (resp1, sta snapshots over ~2 s, dcount, words read). `arg` is
    /// the card's block argument (0 works in either addressing mode).
    pub fn diag_read(&self, arg: u32) -> (u32, [u32; 4], u32, u32) {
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
    pub fn stop_transmission(&self) -> Result<u32, Error> {
        command(12, 0, RESP_SHORT, false)
    }

    /// Reset the host's data path state machine (DCTRL FIFORST + a
    /// fresh DPSM setup happens on the next transfer anyway).
    pub fn host_data_reset(&self) {
        set(ICR, 0xFFFF_FFFF);
        set(DCTRL, 1 << 13); // FIFORST
    }
}
