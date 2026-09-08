//! The SD/MMC host (UM11126 chapter 22), a Synopsys DesignWare
//! mobile storage host, driven by the CPU through its FIFO.
//!
//! The manual's sequence (22.8.2.1): pin functions, interrupts masked
//! and every raw status cleared, `CTRL.INT_ENABLE`, the card
//! enumerated at 400 kHz, then the clock raised. Clock changes go
//! through the command register with `UPDATE_CLOCK_REGISTERS_ONLY`
//! and never during a transfer (22.8.2.3); the host's own divider is
//! bypassed and the card clock is the SDIO clock SYSCON makes, here
//! the 96 MHz FRO through `SDIOCLKDIV`. A command is `CMDARG` then
//! `CMD` with `START_CMD`, then `RINTSTS.CDONE` and the three response
//! error bits (22.8.2.4); a block read adds `BYTCNT` and `BLKSIZ`,
//! `DATA_EXPECTED`, and draining the FIFO until `DTO` (22.8.2.6). A
//! long response has its most significant word in `RESP3`, which is
//! already the layout the card layer wants.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::{BlockError, SdDir, SdHost, SdResponse};

use super::syscon;

const SDIF: usize = 0x4009_B000;
const CTRL: usize = SDIF + 0x000;
const PWREN: usize = SDIF + 0x004;
const CLKDIV: usize = SDIF + 0x008;
const CLKENA: usize = SDIF + 0x010;
const TMOUT: usize = SDIF + 0x014;
const CTYPE: usize = SDIF + 0x018;
const BLKSIZ: usize = SDIF + 0x01C;
const BYTCNT: usize = SDIF + 0x020;
const INTMASK: usize = SDIF + 0x024;
const CMDARG: usize = SDIF + 0x028;
const CMD: usize = SDIF + 0x02C;
const RESP0: usize = SDIF + 0x030;
const RINTSTS: usize = SDIF + 0x044;
const STATUS: usize = SDIF + 0x048;
const FIFOTH: usize = SDIF + 0x04C;
const CDETECT: usize = SDIF + 0x050;
const WRTPRT: usize = SDIF + 0x054;
const BMOD: usize = SDIF + 0x080;
const FIFO: usize = SDIF + 0x200;

const CTRL_CONTROLLER_RESET: u32 = 1 << 0;
const CTRL_FIFO_RESET: u32 = 1 << 1;
const CTRL_DMA_RESET: u32 = 1 << 2;
const CTRL_INT_ENABLE: u32 = 1 << 4;
const CLKENA_CCLK: u32 = 1;
const CMD_RESPONSE_EXPECT: u32 = 1 << 6;
const CMD_RESPONSE_LENGTH: u32 = 1 << 7;
const CMD_CHECK_RESPONSE_CRC: u32 = 1 << 8;
const CMD_DATA_EXPECTED: u32 = 1 << 9;
const CMD_READ_WRITE: u32 = 1 << 10;
const CMD_WAIT_PRVDATA_COMPLETE: u32 = 1 << 13;
const CMD_SEND_INITIALIZATION: u32 = 1 << 15;
const CMD_UPDATE_CLOCK_REGISTERS_ONLY: u32 = 1 << 21;
const CMD_USE_HOLD_REG: u32 = 1 << 29;
const CMD_START: u32 = 1 << 31;
const RINTSTS_RE: u32 = 1 << 1;
const RINTSTS_CDONE: u32 = 1 << 2;
const RINTSTS_DTO: u32 = 1 << 3;
const RINTSTS_RCRC: u32 = 1 << 6;
const RINTSTS_DCRC: u32 = 1 << 7;
const RINTSTS_RTO: u32 = 1 << 8;
const RINTSTS_DRTO: u32 = 1 << 9;
const RINTSTS_HTO: u32 = 1 << 10;
const RINTSTS_HLE: u32 = 1 << 12;
const RINTSTS_SBE: u32 = 1 << 13;
const RINTSTS_EBE: u32 = 1 << 15;
const STATUS_FIFO_EMPTY: u32 = 1 << 2;
const STATUS_FIFO_FULL: u32 = 1 << 3;
const STATUS_DATA_BUSY: u32 = 1 << 9;
const STATUS_FIFO_COUNT_SHIFT: u32 = 17;

const SRC_HZ: u32 = 96_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// No response at all, or the transfer never finished.
    Timeout,
    /// The card answered with a bad CRC, on the command or the data.
    Crc,
    /// A response error, a start or end bit error, or the host locked.
    Bus,
    /// Nothing the CPU path handles (a shape other than one block).
    Unsupported,
}

impl BlockError for Error {
    fn is_timeout(&self) -> bool {
        matches!(self, Error::Timeout)
    }
}

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn spin(f: impl Fn() -> bool) -> bool {
    for _ in 0..4_000_000u32 {
        if f() {
            return true;
        }
    }
    false
}

/// Whether a card is in the slot: `CDETECT` reads low for present
/// (22.6.20).
pub fn card_present() -> bool {
    reg(CDETECT) & 1 == 0
}

/// Whether the slot's write-protect switch is set (22.6.21).
pub fn write_protected() -> bool {
    reg(WRTPRT) & 1 != 0
}

/// Load the clock registers into the host: a command with only
/// `UPDATE_CLOCK_REGISTERS_ONLY`, which raises no `CDONE` (22.8.2.3).
fn load_clock() -> Result<(), Error> {
    set(CMD, CMD_START | CMD_UPDATE_CLOCK_REGISTERS_ONLY | CMD_WAIT_PRVDATA_COMPLETE);
    if spin(|| reg(CMD) & CMD_START == 0) {
        Ok(())
    } else {
        Err(Error::Timeout)
    }
}

/// The card clock from the 96 MHz FRO through SYSCON's divider, the
/// host's own bypassed; `hz` rounds down to what the divider has.
fn card_clock(hz: u32) -> Result<(), Error> {
    set(CLKENA, 0);
    load_clock()?;
    let div = (SRC_HZ / hz.max(1)).clamp(1, 256);
    syscon::sdio_clock(div);
    // The sample and drive delays NXP's driver applies at every speed
    // (3 ns and 7.75 ns, `fsl_sdif.h`): without them every data block
    // at 24 MHz failed its CRC on this board, while 12 MHz was fine.
    syscon::sdio_clock_delays(12, 31);
    set(CLKDIV, 0);
    set(CLKENA, CLKENA_CCLK);
    load_clock()
}

/// One command: argument, command word, wait for done, then the
/// response errors (22.8.2.4).
fn issue(idx: u8, arg: u32, flags: u32) -> Result<(), Error> {
    set(RINTSTS, 0xFFFF_FFFF);
    set(CMDARG, arg);
    set(CMD, CMD_START | CMD_WAIT_PRVDATA_COMPLETE | CMD_USE_HOLD_REG | flags | (idx as u32 & 0x3F));
    if !spin(|| reg(CMD) & CMD_START == 0) {
        return Err(Error::Timeout);
    }
    if !spin(|| reg(RINTSTS) & (RINTSTS_CDONE | RINTSTS_HLE) != 0) {
        return Err(Error::Timeout);
    }
    let st = reg(RINTSTS);
    if st & RINTSTS_HLE != 0 {
        set(RINTSTS, RINTSTS_HLE);
        return Err(Error::Bus);
    }
    set(RINTSTS, RINTSTS_CDONE);
    if st & RINTSTS_RTO != 0 {
        set(RINTSTS, RINTSTS_RTO);
        return Err(Error::Timeout);
    }
    if st & RINTSTS_RCRC != 0 {
        set(RINTSTS, RINTSTS_RCRC);
        return Err(Error::Crc);
    }
    if st & RINTSTS_RE != 0 {
        set(RINTSTS, RINTSTS_RE);
        return Err(Error::Bus);
    }
    Ok(())
}

pub struct Sdif;

impl Sdif {
    /// Clock, reset and pin the host: the caller has put the pins on
    /// their SD function already.
    pub fn new() -> Sdif {
        Sdif
    }
}

impl Default for Sdif {
    fn default() -> Self {
        Self::new()
    }
}

impl SdHost for Sdif {
    type Error = Error;

    fn reset(&self) -> Result<(), Error> {
        syscon::sdio_clock(256);
        syscon::enable(syscon::SDIO);
        set(CTRL, CTRL_CONTROLLER_RESET | CTRL_FIFO_RESET | CTRL_DMA_RESET);
        if !spin(|| reg(CTRL) & (CTRL_CONTROLLER_RESET | CTRL_FIFO_RESET | CTRL_DMA_RESET) == 0) {
            return Err(Error::Timeout);
        }
        set(BMOD, 0); // the CPU moves the data, not the internal DMA
        set(INTMASK, 0);
        set(RINTSTS, 0xFFFF_FFFF);
        set(CTRL, CTRL_INT_ENABLE);
        set(TMOUT, 0xFFFF_FF40); // data time-out at its longest, response 0x40
        set(FIFOTH, (15 << 16) | 16); // RX mark 15, TX mark 16 (half the 32-word FIFO)
        set(CTYPE, 0); // 1-bit bus
        set(PWREN, 1);
        card_clock(400_000)?;
        // The initialisation clocks ride on the first command.
        thyra_kernel::sched::sleep_ms(10);
        issue(0, 0, CMD_SEND_INITIALIZATION)
    }

    fn delay_ms(&self, ms: u32) {
        thyra_kernel::sched::sleep_ms(ms);
    }

    fn command(&self, idx: u8, arg: u32, resp: SdResponse) -> Result<u32, Error> {
        let flags = match resp {
            SdResponse::None => 0,
            SdResponse::Short | SdResponse::ShortBusy => CMD_RESPONSE_EXPECT | CMD_CHECK_RESPONSE_CRC,
            SdResponse::ShortNoCrc => CMD_RESPONSE_EXPECT,
            SdResponse::Long => CMD_RESPONSE_EXPECT | CMD_RESPONSE_LENGTH,
        };
        issue(idx, arg, flags)?;
        if resp == SdResponse::ShortBusy && !spin(|| reg(STATUS) & STATUS_DATA_BUSY == 0) {
            return Err(Error::Timeout);
        }
        Ok(reg(RESP0))
    }

    fn long_response(&self) -> [u32; 4] {
        [reg(RESP0 + 12), reg(RESP0 + 8), reg(RESP0 + 4), reg(RESP0)]
    }

    fn transfer(&self, idx: u8, arg: u32, dir: SdDir, buf: &mut [u8], block_len: usize) -> Result<u32, Error> {
        if buf.len() != 512 || block_len != 512 {
            return Err(Error::Unsupported);
        }
        set(CTRL, reg(CTRL) | CTRL_FIFO_RESET);
        if !spin(|| reg(CTRL) & CTRL_FIFO_RESET == 0) {
            return Err(Error::Timeout);
        }
        set(BLKSIZ, 512);
        set(BYTCNT, 512);
        let mut flags = CMD_RESPONSE_EXPECT | CMD_CHECK_RESPONSE_CRC | CMD_DATA_EXPECTED;
        if dir == SdDir::Write {
            flags |= CMD_READ_WRITE;
        }
        issue(idx, arg, flags)?;
        let resp = reg(RESP0);
        match dir {
            SdDir::Read => {
                for chunk in buf.chunks_exact_mut(4) {
                    if !spin(|| reg(STATUS) & STATUS_FIFO_EMPTY == 0 || reg(RINTSTS) & (RINTSTS_DRTO | RINTSTS_DCRC) != 0) {
                        return Err(Error::Timeout);
                    }
                    if reg(STATUS) & STATUS_FIFO_EMPTY != 0 {
                        break;
                    }
                    chunk.copy_from_slice(&reg(FIFO).to_le_bytes());
                }
            }
            SdDir::Write => {
                for chunk in buf.chunks_exact(4) {
                    if !spin(|| reg(STATUS) & STATUS_FIFO_FULL == 0) {
                        return Err(Error::Timeout);
                    }
                    set(FIFO, u32::from_le_bytes(chunk.try_into().unwrap()));
                }
            }
        }
        if !spin(|| reg(RINTSTS) & (RINTSTS_DTO | RINTSTS_DRTO | RINTSTS_DCRC | RINTSTS_SBE | RINTSTS_EBE | RINTSTS_HTO) != 0) {
            return Err(Error::Timeout);
        }
        let st = reg(RINTSTS);
        set(RINTSTS, st & (RINTSTS_DTO | RINTSTS_DRTO | RINTSTS_DCRC | RINTSTS_SBE | RINTSTS_EBE | RINTSTS_HTO));
        if st & (RINTSTS_DRTO | RINTSTS_DCRC | RINTSTS_SBE | RINTSTS_EBE | RINTSTS_HTO) != 0 {
            thyra_kernel::kprintln!("sdif: data phase of CMD{idx} ended with RINTSTS {st:#010x}, STATUS {:#010x}", reg(STATUS));
        }
        if st & RINTSTS_DCRC != 0 {
            return Err(Error::Crc);
        }
        if st & (RINTSTS_DRTO | RINTSTS_HTO) != 0 {
            return Err(Error::Timeout);
        }
        if st & (RINTSTS_SBE | RINTSTS_EBE) != 0 {
            return Err(Error::Bus);
        }
        // A write finishes when the card releases the data line.
        if dir == SdDir::Write && !spin(|| reg(STATUS) & STATUS_DATA_BUSY == 0) {
            return Err(Error::Timeout);
        }
        let _ = reg(STATUS) >> STATUS_FIFO_COUNT_SHIFT;
        Ok(resp)
    }

    fn set_clock(&self, hz: u32) {
        let _ = card_clock(hz);
    }

    /// `CTYPE` bit 0: card 0 on a 4-bit bus (22.6.6).
    fn set_bus_width(&self, four: bool) {
        set(CTYPE, four as u32);
    }
}
