//! GPDMA0: memory-to-memory block transfers.
//!
//! The XMC4's DMA is a Synopsys DesignWare controller, so the register
//! names below (SAR, DAR, CTLL/CTLH, CFGL/CFGH, CHENREG) are that IP's
//! rather than Infineon's own dialect. Register addresses and bit
//! positions come from the XMC4700 CMSIS header.
//!
//! Only what a kernel actually needs so far: a blocking block copy,
//! polled. No interrupts, no linked lists, no peripheral handshaking.
//! Those matter when a driver wants a transfer running behind it; this
//! is the layer that proves the controller works and gives `dmatest`
//! something to measure.
//!
//! Two things this IP will catch you on:
//!
//! - **A channel is enabled through a write-enable gate.** `CHENREG`
//!   ignores a channel's bit unless the matching bit eight positions up
//!   is set in the same write, which is how several channels share one
//!   register without read-modify-write races. Writing the bit alone
//!   does nothing at all, silently.
//! - **A block is at most 4095 transfers.** `BLOCK_TS` is twelve bits,
//!   so anything longer is several blocks; [`copy32`] loops.

use core::ptr::{read_volatile, write_volatile};

use super::scu;

const GPDMA0: usize = 0x5001_4000;
/// Channel 0's register block. Channels are 0x58 apart.
const CH0: usize = GPDMA0;
const CH_SAR: usize = 0x00;
const CH_DAR: usize = 0x08;
const CH_CTLL: usize = 0x18;
const CH_CTLH: usize = 0x1c;
const CH_CFGL: usize = 0x40;
const CH_CFGH: usize = 0x44;

const RAWTFR: usize = 0x5001_42C0;
const CLEARTFR: usize = 0x5001_4338;
const CLEARERR: usize = 0x5001_4358;
const RAWERR: usize = 0x5001_42E0;
const DMACFGREG: usize = 0x5001_4398;
const CHENREG: usize = 0x5001_43A0;

const DMA_EN: u32 = 1 << 0;

/// Transfer width 2 is 32 bits, in both the source and destination
/// fields; the field encodes the log2 of the byte width.
const CTLL_DST_W32: u32 = 2 << 1;
const CTLL_SRC_W32: u32 = 2 << 4;
/// Both address increments are 0 for "increment"; naming them keeps the
/// intent visible next to the widths.
const CTLL_DINC_UP: u32 = 0 << 7;
const CTLL_SINC_UP: u32 = 0 << 9;
/// Transfer type 0: memory to memory, with the controller itself as the
/// flow controller (nothing else knows when this is done).
const CTLL_TT_M2M: u32 = 0 << 20;

/// The largest block one descriptor can carry, from BLOCK_TS's width.
const MAX_BLOCK: usize = 4095;

/// GPDMA0 sits behind a clock gate and a reset, both bit 4 of the
/// third set.
const PERIPH2_DMA0: u32 = 1 << 4;

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// Ungate the controller and enable it. Idempotent, and cheap enough to
/// call before each use rather than tracking whether it has run.
pub fn init() {
    scu::enable_set2_with_reset(PERIPH2_DMA0);
    set(DMACFGREG, DMA_EN);
}

/// Whether the controller is powered and enabled.
pub fn enabled() -> bool {
    reg(DMACFGREG) & DMA_EN != 0
}

/// Copy `src` into `dst` with the DMA, blocking until it finishes.
///
/// False if the lengths differ, if a block reports a bus error, or if a
/// block does not finish within its budget. The addresses are whatever
/// the caller passes: the controller reaches flash and both SRAMs, and
/// nothing here checks that a region is readable.
pub fn copy32(dst: &mut [u32], src: &[u32]) -> bool {
    if dst.len() != src.len() {
        return false;
    }
    init();

    let mut done = 0usize;
    while done < src.len() {
        let n = (src.len() - done).min(MAX_BLOCK);

        // A channel that is still enabled from a previous transfer
        // would ignore the new descriptor, so insist it is idle first.
        if !wait(|| reg(CHENREG) & 1 == 0) {
            return false;
        }
        set(CLEARTFR, 1);
        set(CLEARERR, 1);

        set(CH0 + CH_SAR, src[done..].as_ptr() as u32);
        set(CH0 + CH_DAR, dst[done..].as_mut_ptr() as u32);
        set(
            CH0 + CH_CTLL,
            CTLL_TT_M2M | CTLL_SRC_W32 | CTLL_DST_W32 | CTLL_SINC_UP | CTLL_DINC_UP,
        );
        set(CH0 + CH_CTLH, n as u32);
        // Neither end is a peripheral, so no handshaking and no
        // priority games: the defaults say exactly that.
        set(CH0 + CH_CFGL, 0);
        set(CH0 + CH_CFGH, 0);

        // The write-enable bit is not optional; see the module note.
        set(CHENREG, 1 | 1 << 8);

        if !wait(|| reg(RAWTFR) & 1 != 0 || reg(RAWERR) & 1 != 0) {
            return false;
        }
        if reg(RAWERR) & 1 != 0 {
            set(CLEARERR, 1);
            return false;
        }
        set(CLEARTFR, 1);
        done += n;
    }
    true
}

/// Poll `f` until true. The bound is generous against the longest block
/// this driver issues and short enough that a controller that never
/// answers costs a command rather than the board.
fn wait(f: impl Fn() -> bool) -> bool {
    for _ in 0..1_000_000u32 {
        if f() {
            return true;
        }
    }
    false
}
