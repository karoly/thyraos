//! DMA0 (UM11126 chapter 21), for now a memory-to-memory copy.
//!
//! Channels are described by a 16-byte entry in a table the controller
//! reads from `SRAMBASE`, which must sit on a 512-byte boundary
//! (21.6.3). An entry holds the source and destination *end*
//! addresses, the address of the last item when the pointer
//! increments (21.5.2), and a link to the next descriptor. The count
//! lives in the channel's `XFERCFG` as the transfer count minus one,
//! at most 1024 transfers per descriptor. A software-triggered move
//! is `CTRL.ENABLE`, the entry written, the channel enabled, and
//! `XFERCFG` written with `CFGVALID` and `SWTRIG`; the controller
//! clears `ACTIVE` and `BUSY` when it is done (21.3, 21.6.18).

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const DMA0: usize = 0x4008_2000;
const CTRL: usize = DMA0 + 0x000;
const SRAMBASE: usize = DMA0 + 0x008;
const ENABLESET0: usize = DMA0 + 0x020;
const ENABLECLR0: usize = DMA0 + 0x028;
const ACTIVE0: usize = DMA0 + 0x030;
const BUSY0: usize = DMA0 + 0x038;
const ERRINT0: usize = DMA0 + 0x040;
const INTA0: usize = DMA0 + 0x058;
const ABORT0: usize = DMA0 + 0x078;
const CHANNEL0: usize = DMA0 + 0x400;
const CH_CFG: usize = 0x0;
const CH_XFERCFG: usize = 0x8;

const CTRL_ENABLE: u32 = 1;
const XFERCFG_CFGVALID: u32 = 1 << 0;
const XFERCFG_SWTRIG: u32 = 1 << 2;
const XFERCFG_SETINTA: u32 = 1 << 4;
const XFERCFG_WIDTH_32: u32 = 2 << 8;
const XFERCFG_SRCINC_1: u32 = 1 << 12;
const XFERCFG_DSTINC_1: u32 = 1 << 14;
const XFERCFG_COUNT_SHIFT: u32 = 16;

pub const CHANNELS: usize = 23;
/// The most transfers one descriptor carries (XFERCOUNT is 10 bits).
pub const MAX_TRANSFERS: usize = 1024;

/// One channel's descriptor: reserved (the reload configuration),
/// source end, destination end, next.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Descriptor {
    xfercfg: u32,
    src_end: u32,
    dst_end: u32,
    next: u32,
}

#[repr(C, align(512))]
struct Table([Descriptor; CHANNELS]);

static mut TABLE: Table = Table([Descriptor { xfercfg: 0, src_end: 0, dst_end: 0, next: 0 }; CHANNELS]);

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn channel(n: usize, off: usize) -> usize {
    CHANNEL0 + n * 0x10 + off
}

/// Clock the controller and point it at the descriptor table.
pub fn init() {
    syscon::enable(syscon::DMA0);
    set(SRAMBASE, core::ptr::addr_of!(TABLE) as u32);
    set(CTRL, CTRL_ENABLE);
}

/// Whether the controller is enabled, from `CTRL`.
pub fn enabled() -> bool {
    reg(CTRL) & CTRL_ENABLE != 0
}

/// Copy `src` into `dst` word by word on `ch`, blocking until the
/// controller reports the channel idle. False if a transfer never
/// finishes or the controller flags an error; the buffers may then be
/// partly written.
pub fn copy32(ch: usize, dst: &mut [u32], src: &[u32]) -> bool {
    let n = dst.len().min(src.len());
    if ch >= CHANNELS || n == 0 {
        return false;
    }
    init();
    let bit = 1u32 << ch;
    for (i, start) in (0..n).step_by(MAX_TRANSFERS).enumerate() {
        let len = (n - start).min(MAX_TRANSFERS);
        let src_end = src[start + len - 1..].as_ptr() as u32;
        let dst_end = dst[start + len - 1..].as_mut_ptr() as u32;
        // SAFETY: one caller at a time per channel is the contract;
        // the table is only read by the controller.
        unsafe {
            let d = core::ptr::addr_of_mut!(TABLE.0[ch]);
            d.write_volatile(Descriptor { xfercfg: 0, src_end, dst_end, next: 0 });
        }
        set(ERRINT0, bit);
        set(INTA0, bit);
        set(channel(ch, CH_CFG), 0); // no peripheral request, no hardware trigger
        set(ENABLESET0, bit);
        set(
            channel(ch, CH_XFERCFG),
            XFERCFG_CFGVALID
                | XFERCFG_SWTRIG
                | XFERCFG_SETINTA
                | XFERCFG_WIDTH_32
                | XFERCFG_SRCINC_1
                | XFERCFG_DSTINC_1
                | (((len - 1) as u32) << XFERCFG_COUNT_SHIFT),
        );
        let mut done = false;
        for _ in 0..1_000_000u32 {
            if reg(ACTIVE0) & bit == 0 && reg(BUSY0) & bit == 0 {
                done = true;
                break;
            }
        }
        if !done || reg(ERRINT0) & bit != 0 {
            set(ABORT0, bit);
            set(ENABLECLR0, bit);
            return false;
        }
        let _ = i;
    }
    set(ENABLECLR0, bit);
    true
}
