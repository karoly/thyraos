//! FlexCAN0 on the MCX N947: classic CAN frames at a chosen bit rate,
//! received by interrupt into a caller's wait, sent from one message
//! buffer. The block is NXP's FlexCAN with FD (`CAN0` at 0x400D_4000,
//! IRQ 62, 32 message buffers, the register layout and bit positions
//! from the device header `MCXN947_cm33_core0.h`; the pins P1.10 TXD
//! and P1.11 RXD on function 11 from the board example's pin table).
//! The functional clock is FRO_HF at 48 MHz (`FLEXCAN0CLKSEL` = 3);
//! the engine has no clock selector of its own on this part
//! (`FSL_FEATURE_FLEXCAN_SUPPORT_ENGINE_CLK_SEL_REMOVE`).
//!
//! Message buffers 0 to 7 receive, any identifier (individual masks all
//! zero); buffer 8 transmits. FD frames are a later step: the buffers
//! are 16 bytes each here (`FDCTRL.MBDSR0` = 0), which is the classic
//! layout the header calls WORD_8B.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

use thyra_kernel::sync::Semaphore;

use super::{port, syscon};

pub const BASE: usize = 0x400D_4000;
pub const IRQ: usize = 62;
const CLOCK_HZ: u32 = 48_000_000;

const MCR: usize = 0x00;
const CTRL1: usize = 0x04;
const TIMER: usize = 0x08;
const RXMGMASK: usize = 0x10;
const RX14MASK: usize = 0x14;
const RX15MASK: usize = 0x18;
const ECR: usize = 0x1C;
const ESR1: usize = 0x20;
const IMASK1: usize = 0x28;
const IFLAG1: usize = 0x30;
const CTRL2: usize = 0x34;
const MB: usize = 0x80;
const MB_STRIDE: usize = 0x10;
const RXIMR: usize = 0x880;
const FDCTRL: usize = 0xC00;

const MCR_MDIS: u32 = 1 << 31;
const MCR_FRZ: u32 = 1 << 30;
const MCR_HALT: u32 = 1 << 28;
const MCR_NOTRDY: u32 = 1 << 27;
const MCR_SOFTRST: u32 = 1 << 25;
const MCR_FRZACK: u32 = 1 << 24;
const MCR_SUPV: u32 = 1 << 23;
const MCR_LPMACK: u32 = 1 << 20;
const MCR_SRXDIS: u32 = 1 << 17;
const MCR_IRMQ: u32 = 1 << 16;
const MCR_MAXMB_MASK: u32 = 0x7F;

const CTRL1_LPB: u32 = 1 << 12;
const CTRL1_LOM: u32 = 1 << 3;
const CTRL2_EACEN: u32 = 1 << 16;
const CTRL2_RRS: u32 = 1 << 17;

const ESR1_FLTCONF_MASK: u32 = 0x30;
const ESR1_FLTCONF_SHIFT: u32 = 4;

/// Message buffer control word.
const CS_CODE_SHIFT: u32 = 24;
const CS_SRR: u32 = 1 << 22;
const CS_IDE: u32 = 1 << 21;
const CS_RTR: u32 = 1 << 20;
const CS_DLC_SHIFT: u32 = 16;
const CODE_RX_INACTIVE: u32 = 0x0;
const CODE_RX_EMPTY: u32 = 0x4;
const CODE_TX_INACTIVE: u32 = 0x8;
const CODE_TX_DATA: u32 = 0xC;
const ID_STD_SHIFT: u32 = 18;
const ID_EXT_MASK: u32 = 0x1FFF_FFFF;

pub const RX_MBS: usize = 8;
pub const TX_MB: usize = 8;
pub const MB_COUNT: u32 = 32;

/// One classic frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub id: u32,
    pub extended: bool,
    pub remote: bool,
    pub len: u8,
    pub data: [u8; 8],
    /// The block's free-running timer at reception.
    pub timestamp: u16,
}

impl Frame {
    pub fn new(id: u32, data: &[u8]) -> Frame {
        let mut f = Frame { id, extended: id > 0x7FF, ..Default::default() };
        f.len = data.len().min(8) as u8;
        f.data[..f.len as usize].copy_from_slice(&data[..f.len as usize]);
        f
    }
}

static RECEIVED: Semaphore = Semaphore::new(0);
static IRQS: AtomicU32 = AtomicU32::new(0);
static RX_COUNT: AtomicU32 = AtomicU32::new(0);
static TX_COUNT: AtomicU32 = AtomicU32::new(0);
static OVERRUNS: AtomicU32 = AtomicU32::new(0);

#[inline]
fn reg(off: usize) -> u32 {
    unsafe { read_volatile((BASE + off) as *const u32) }
}
#[inline]
fn set(off: usize, v: u32) {
    unsafe { write_volatile((BASE + off) as *mut u32, v) }
}
fn mb(i: usize, word: usize) -> usize {
    MB + i * MB_STRIDE + word * 4
}

/// Bit timing for `bitrate` from the 48 MHz clock: 16 time quanta per
/// bit, the sample point at 81 %, resynchronisation up to 3 quanta:
/// sync 1, propagation 7, phase 1 of 5, phase 2 of 3. Returns the
/// CTRL1 timing fields, or None when no integer prescaler gives it.
fn timing(bitrate: u32) -> Option<u32> {
    let tq = 16;
    if bitrate == 0 || CLOCK_HZ % (bitrate * tq) != 0 {
        return None;
    }
    let presdiv = CLOCK_HZ / (bitrate * tq) - 1;
    if presdiv > 255 {
        return None;
    }
    let (propseg, pseg1, pseg2, rjw) = (6u32, 4u32, 2u32, 2u32);
    Some((presdiv << 24) | (rjw << 22) | (pseg1 << 19) | (pseg2 << 16) | propseg)
}

fn irq_handler() {
    IRQS.fetch_add(1, Ordering::Relaxed);
    // Mask the receive buffers until the reader drains them (it unmasks
    // again), so a full buffer cannot storm the core.
    set(IMASK1, 0);
    RECEIVED.release();
}

fn wait_mcr(mask: u32, want_set: bool) -> bool {
    for _ in 0..1_000_000 {
        if ((reg(MCR) & mask) != 0) == want_set {
            return true;
        }
    }
    false
}

/// Bring the block up at `bitrate`, receiving every identifier into
/// buffers 0 to 7. `loopback` ties the transmitter to the receiver
/// inside the block, for a self-test without a bus.
pub fn up(bitrate: u32, loopback: bool) -> Result<(), &'static str> {
    let ctrl1_timing = timing(bitrate).ok_or("no bit timing for that rate from 48 MHz")?;
    port::function(1, 10, 11);
    port::function_pull(1, 11, 11, port::Pull::Up);
    syscon::flexcan_clock(0, syscon::FLEXCAN_CLK_FRO_HF, 1);
    syscon::enable(syscon::FLEXCAN0);

    // Out of the disabled state, then a soft reset, then freeze.
    set(MCR, reg(MCR) & !MCR_MDIS);
    if !wait_mcr(MCR_LPMACK, false) {
        return Err("the block did not leave low power (no clock?)");
    }
    set(MCR, reg(MCR) | MCR_SOFTRST);
    if !wait_mcr(MCR_SOFTRST, false) {
        return Err("soft reset did not complete");
    }
    set(MCR, reg(MCR) | MCR_FRZ | MCR_HALT);
    if !wait_mcr(MCR_FRZACK, true) {
        return Err("freeze not acknowledged");
    }

    // Every buffer inactive, every individual mask "don't care".
    for i in 0..MB_COUNT as usize {
        set(mb(i, 0), 0);
        set(mb(i, 1), 0);
        set(mb(i, 2), 0);
        set(mb(i, 3), 0);
        set(RXIMR + i * 4, 0);
    }
    set(RXMGMASK, 0);
    set(RX14MASK, 0);
    set(RX15MASK, 0);
    set(FDCTRL, 0);
    let mut mcr = reg(MCR) & !MCR_MAXMB_MASK;
    mcr |= MB_COUNT - 1;
    mcr |= MCR_IRMQ | MCR_SUPV;
    if loopback {
        mcr &= !MCR_SRXDIS;
    } else {
        mcr |= MCR_SRXDIS;
    }
    set(MCR, mcr);
    let mut ctrl1 = ctrl1_timing;
    if loopback {
        ctrl1 |= CTRL1_LPB;
    }
    set(CTRL1, ctrl1);
    // Remote requests stored as they come, filters match on the
    // identifier and the extended bit as they should.
    set(CTRL2, reg(CTRL2) | CTRL2_EACEN | CTRL2_RRS);

    for i in 0..RX_MBS {
        set(mb(i, 0), CODE_RX_EMPTY << CS_CODE_SHIFT);
    }
    set(mb(TX_MB, 0), CODE_TX_INACTIVE << CS_CODE_SHIFT);
    set(IFLAG1, 0xFFFF_FFFF);
    thyra_kernel::irq::register(IRQ, irq_handler);
    set(IMASK1, (1 << RX_MBS) - 1);

    set(MCR, reg(MCR) & !(MCR_FRZ | MCR_HALT));
    if !wait_mcr(MCR_FRZACK, false) || !wait_mcr(MCR_NOTRDY, false) {
        return Err("the block did not start");
    }
    Ok(())
}

/// Listen only: no acknowledgements, no transmissions, for watching a
/// bus without disturbing it.
pub fn listen_only(on: bool) {
    set(MCR, reg(MCR) | MCR_FRZ | MCR_HALT);
    wait_mcr(MCR_FRZACK, true);
    let c = reg(CTRL1);
    set(CTRL1, if on { c | CTRL1_LOM } else { c & !CTRL1_LOM });
    set(MCR, reg(MCR) & !(MCR_FRZ | MCR_HALT));
    wait_mcr(MCR_FRZACK, false);
}

/// Send one frame from the transmit buffer; waits for the previous
/// one to leave, up to `timeout` polls. False when the bus never took
/// it (no other node, no acknowledgement, bus off).
pub fn send(f: &Frame, timeout: u32) -> bool {
    let flag = 1u32 << TX_MB;
    // The buffer must be free: the previous frame's flag, or its code
    // back at inactive.
    let mut free = false;
    for _ in 0..timeout {
        let code = (reg(mb(TX_MB, 0)) >> CS_CODE_SHIFT) & 0xF;
        if code == CODE_TX_INACTIVE || reg(IFLAG1) & flag != 0 {
            free = true;
            break;
        }
    }
    if !free {
        return false;
    }
    set(IFLAG1, flag);
    set(mb(TX_MB, 0), CODE_TX_INACTIVE << CS_CODE_SHIFT);
    let (id, cs_id) = if f.extended {
        (f.id & ID_EXT_MASK, CS_IDE | CS_SRR)
    } else {
        ((f.id & 0x7FF) << ID_STD_SHIFT, 0)
    };
    set(mb(TX_MB, 1), id);
    let mut w = [0u32; 2];
    for (i, b) in f.data.iter().enumerate().take(f.len as usize) {
        w[i / 4] |= (*b as u32) << (24 - 8 * (i % 4));
    }
    set(mb(TX_MB, 2), w[0]);
    set(mb(TX_MB, 3), w[1]);
    let mut cs = (CODE_TX_DATA << CS_CODE_SHIFT) | ((f.len as u32 & 0xF) << CS_DLC_SHIFT) | cs_id;
    if f.remote {
        cs |= CS_RTR;
    }
    set(mb(TX_MB, 0), cs);
    for _ in 0..timeout {
        if reg(IFLAG1) & flag != 0 {
            set(IFLAG1, flag);
            TX_COUNT.fetch_add(1, Ordering::Relaxed);
            return true;
        }
    }
    false
}

/// Take one received frame out of the receive buffers, if any holds one.
fn take() -> Option<Frame> {
    let flags = reg(IFLAG1) & ((1 << RX_MBS) - 1);
    if flags == 0 {
        return None;
    }
    let i = flags.trailing_zeros() as usize;
    // Reading the control word locks the buffer; the timer read at the
    // end unlocks it.
    let cs = reg(mb(i, 0));
    let id = reg(mb(i, 1));
    let w0 = reg(mb(i, 2));
    let w1 = reg(mb(i, 3));
    let _ = reg(TIMER);
    set(IFLAG1, 1 << i);
    let code = (cs >> CS_CODE_SHIFT) & 0xF;
    if code == 0x6 {
        OVERRUNS.fetch_add(1, Ordering::Relaxed);
    }
    let extended = cs & CS_IDE != 0;
    let mut f = Frame {
        id: if extended { id & ID_EXT_MASK } else { (id >> ID_STD_SHIFT) & 0x7FF },
        extended,
        remote: cs & CS_RTR != 0,
        len: ((cs >> CS_DLC_SHIFT) & 0xF).min(8) as u8,
        data: [0; 8],
        timestamp: cs as u16,
    };
    for k in 0..8 {
        let w = if k < 4 { w0 } else { w1 };
        f.data[k] = (w >> (24 - 8 * (k % 4))) as u8;
    }
    // The buffer takes the next frame; the code write leaves it empty
    // again whether or not it overran.
    set(mb(i, 0), CODE_RX_EMPTY << CS_CODE_SHIFT);
    RX_COUNT.fetch_add(1, Ordering::Relaxed);
    Some(f)
}

/// Wait up to `ticks` for a frame.
pub fn recv(ticks: u32) -> Option<Frame> {
    loop {
        if let Some(f) = take() {
            return Some(f);
        }
        set(IMASK1, (1 << RX_MBS) - 1);
        if let Some(f) = take() {
            return Some(f);
        }
        if !RECEIVED.acquire_timeout(ticks) {
            return take();
        }
    }
}

/// The block's health: (fault state 0 active, 1 passive, 2 bus off;
/// transmit errors; receive errors; frames sent; frames received;
/// interrupts; overruns).
pub fn stats() -> (u32, u32, u32, u32, u32, u32, u32) {
    let esr = reg(ESR1);
    let ecr = reg(ECR);
    (
        (esr & ESR1_FLTCONF_MASK) >> ESR1_FLTCONF_SHIFT,
        ecr & 0xFF,
        (ecr >> 8) & 0xFF,
        TX_COUNT.load(Ordering::Relaxed),
        RX_COUNT.load(Ordering::Relaxed),
        IRQS.load(Ordering::Relaxed),
        OVERRUNS.load(Ordering::Relaxed),
    )
}

pub fn raw(off: usize) -> u32 {
    reg(off & !3)
}

#[allow(dead_code)]
const _: () = assert!(CODE_RX_INACTIVE == 0);
