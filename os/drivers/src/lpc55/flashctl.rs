//! The flash controller, driven directly (UM11126 chapter 5), for a
//! run-time store inside the internal flash.
//!
//! The ROM's flash driver is what NXP recommends, but it keeps its
//! stack in the bottom of SRAM0 and its data in SRAMX (8.3.4.2, and
//! the pointer at word 3 of its API tree), which are the kernel's and
//! the cross-core area's, and a call to it took core 0 down even with
//! interrupts off and core 1 held. The controller needs no RAM.
//!
//! Its model (5.7.8, 5.7.9, 5.7.10): addresses are 128-bit flash
//! words, a page is 32 of them (512 bytes), and every command is
//! parameters in `STARTA`, `STOPA` and `DATAW0` to `DATAW3`, the code
//! in `CMD`, then `INT_STATUS.DONE` with `FAIL` and `ERR` beside it.
//! `ERASE_RANGE` erases the pages from STARTA to STOPA; `WRITE` lands
//! one word in the page register at STARTA's column; `PROGRAM` writes
//! the page register into the page at STARTA. A programmed word must
//! not be programmed again without an erase (5.7.13), so this driver
//! only ever programs whole pages into erased pages. Erase and
//! program are proven on the board (a page read back its pattern);
//! telling an erased page from a programmed one is not, see [`read`].
//! Commands run at or below 100 MHz (5.3)
//! with prefetch off (4.5.61), so the core steps down to FRO_HF for
//! them; while the controller works, the array is unreadable and a
//! core fetching from it stalls (5.7.10), so interrupts are off for
//! the duration and core 1 simply waits.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const FLASH: usize = 0x4003_4000;
const CMD: usize = FLASH + 0x000;
const STARTA: usize = FLASH + 0x010;
const STOPA: usize = FLASH + 0x014;
const DATAW0: usize = FLASH + 0x080;
const INT_STATUS: usize = FLASH + 0xFE0;
const INT_CLR_STATUS: usize = FLASH + 0xFE8;

const CMD_READ_SINGLE_WORD: u32 = 3;
const CMD_ERASE_RANGE: u32 = 4;
const CMD_BLANK_CHECK: u32 = 5;
const CMD_WRITE: u32 = 8;
const CMD_PROGRAM: u32 = 12;

const STATUS_FAIL: u32 = 1 << 0;
const STATUS_ERR: u32 = 1 << 1;
const STATUS_DONE: u32 = 1 << 2;
const STATUS_ECC_ERR: u32 = 1 << 3;
const STATUS_ALL: u32 = 0xF;

pub const PAGE: u32 = 512;
const WORDS_PER_PAGE: u32 = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The controller reported FAIL: a bad erase, a time-out.
    Failed,
    /// The controller reported ERR: an illegal parameter.
    Rejected,
    /// DONE never came.
    Timeout,
}

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// Run one command with the parameters already set: clear the status,
/// start it, wait for DONE, read the verdict. Interrupts are off for
/// the wait, because a handler fetching from flash would stall the
/// core against the controller anyway.
fn run(cmd: u32) -> Result<(), Error> {
    thyra_kernel::sched::with_irqs_off(|_| {
        set(INT_CLR_STATUS, STATUS_ALL);
        set(CMD, cmd);
        for _ in 0..4_000_000u32 {
            let st = reg(INT_STATUS);
            if st & STATUS_DONE != 0 {
                if st & STATUS_ERR != 0 {
                    return Err(Error::Rejected);
                }
                if st & STATUS_FAIL != 0 {
                    return Err(Error::Failed);
                }
                return Ok(());
            }
        }
        Err(Error::Timeout)
    })
}

/// Whether commands that change the array step the core down to
/// 96 MHz with prefetch off first (the manual's rule), settable for
/// the experiment that compares the two.
static STEP_DOWN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

pub fn set_step_down(on: bool) {
    STEP_DOWN.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// Hold the core at 96 MHz with prefetch off around a command that
/// changes the array, and restore both afterwards.
fn slow<R>(f: impl FnOnce() -> R) -> R {
    if !STEP_DOWN.load(core::sync::atomic::Ordering::Relaxed) {
        return f();
    }
    let was_pll = syscon::ClockTree::read(0).sel_b == 1;
    if was_pll {
        syscon::main_select_a_fro_hf();
    }
    syscon::flash_prefetch(false);
    let r = f();
    syscon::flash_prefetch(true);
    if was_pll {
        syscon::main_select_pll0();
    }
    r
}

/// The controller's own blank check of the page at byte address
/// `addr`. On this board it answers FAIL for every page, erased or
/// not, including one it has just erased, so nothing here relies on
/// it; it stays for the status line and for the day it is understood.
pub fn blank_check(addr: u32) -> Result<bool, Error> {
    let word = addr / 16;
    set(STARTA, word);
    set(STOPA, word);
    match run(CMD_BLANK_CHECK) {
        Ok(()) => Ok(true),
        Err(Error::Failed) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Erase the page at byte address `addr` (page-aligned).
pub fn erase_page(addr: u32) -> Result<(), Error> {
    let word = addr / 16;
    slow(|| {
        set(STARTA, word);
        set(STOPA, word);
        run(CMD_ERASE_RANGE)
    })
}

/// Program a whole erased page at byte address `addr` (page-aligned)
/// with `data`.
pub fn program_page(addr: u32, data: &[u8; PAGE as usize]) -> Result<(), Error> {
    let base = addr / 16;
    slow(|| {
        for w in 0..WORDS_PER_PAGE {
            set(STARTA, base + w);
            for i in 0..4 {
                let o = (w * 16 + i * 4) as usize;
                set(DATAW0 + i as usize * 4, u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]));
            }
            run(CMD_WRITE)?;
        }
        set(STARTA, base);
        run(CMD_PROGRAM)
    })
}

/// Read `buf` from byte address `addr` over the AHB. Only for pages
/// known to be programmed: an erased page faults the core (5.7.13),
/// and no way to tell the two apart without faulting has been found
/// on this board yet. The controller's blank check answers FAIL for
/// every page, erased or freshly erased alike; its single-word read
/// command returned data unrelated to the address it was given; and
/// a DMA read of a page reported an error whether the page was erased
/// or held data. Until one of those is understood, a store on this
/// flash has no safe read of an unknown page, which is what a file
/// system needs after a reboot.
pub fn read(addr: u32, buf: &mut [u8]) {
    for (i, b) in buf.iter_mut().enumerate() {
        *b = unsafe { read_volatile((addr as usize + i) as *const u8) };
    }
}
