//! DMA0, an eDMA with sixteen channels at 0x4008_0000 (header): memory
//! to memory today, which is what proves the engine.
//!
//! This is the Kinetis eDMA, not the LPC's descriptor ring: each
//! channel is a 4 KiB page (`EDMA_CHANNEL_OFFSET`) holding its control
//! (`CH_CSR` +0x00, with `DONE` and `ACTIVE`; `CH_ES` +0x04 with
//! `ERR`; `CH_INT` +0x08; `CH_MUX` +0x14, the hardware request source,
//! zero for none) and its transfer control descriptor (`TCD_*` from
//! +0x20: source address and signed offset, `ATTR` with the source and
//! destination widths as a power of two, `NBYTES` per minor loop,
//! `SLAST`, destination address and offset, `CITER` and `BITER` major
//! loop counts, `DLAST_SGA`, and `CSR` whose `START` bit begins a
//! software-requested transfer, `DREQ` clearing the request when the
//! major loop ends). NXP's `fsl_edma.c` for the eDMA4: a memory copy
//! is one major iteration whose minor loop is the whole block, widths
//! 4 bytes (code 2), offsets 4, `DREQ` set, `START` written when the
//! channel's mux is zero. The management page's `MP_CSR` (+0x00)
//! holds `HALT`, cleared here, and the arbitration bits, left at reset.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const DMA0: usize = 0x4008_0000;
const MP_CSR: usize = DMA0 + 0x00;
const CH_STRIDE: usize = 0x1000;
const CH_CSR: usize = 0x00;
const CH_ES: usize = 0x04;
const CH_INT: usize = 0x08;
const CH_MUX: usize = 0x14;
const TCD_SADDR: usize = 0x20;
const TCD_SOFF: usize = 0x24;
const TCD_ATTR: usize = 0x26;
const TCD_NBYTES: usize = 0x28;
const TCD_SLAST: usize = 0x2C;
const TCD_DADDR: usize = 0x30;
const TCD_DOFF: usize = 0x34;
const TCD_CITER: usize = 0x36;
const TCD_DLAST_SGA: usize = 0x38;
const TCD_CSR: usize = 0x3C;
const TCD_BITER: usize = 0x3E;

const MP_CSR_HALT: u32 = 1 << 5;
const CH_CSR_DONE: u32 = 1 << 30;
const CH_ES_ERR: u32 = 1 << 31;
const ATTR_SSIZE_SHIFT: u16 = 8;
const SIZE_4_BYTES: u16 = 2;
const CSR_START: u16 = 1 << 0;
const CSR_DREQ: u16 = 1 << 3;

pub const CHANNELS: usize = 16;

fn ch(n: usize) -> usize {
    DMA0 + CH_STRIDE * (n + 1)
}

fn r32(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}

fn w32(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

fn w16(a: usize, v: u16) {
    unsafe { write_volatile(a as *mut u16, v) }
}

/// Clock the engine and take it out of halt.
pub fn init() {
    syscon::enable(syscon::DMA0);
    w32(MP_CSR, r32(MP_CSR) & !MP_CSR_HALT);
}

/// Whether the engine is clocked and not halted, from its registers.
pub fn enabled() -> bool {
    r32(MP_CSR) & MP_CSR_HALT == 0
}

/// Copy `src` into `dst` with channel `n`, word by word, as one major
/// iteration whose minor loop is the whole block. Returns whether the
/// channel reported done without an error; a block whose byte count
/// does not fit one minor loop (30 bits) or an empty one is refused.
pub fn copy32(n: usize, dst: &mut [u32], src: &[u32]) -> bool {
    let len = dst.len().min(src.len());
    let bytes = (len * 4) as u32;
    if n >= CHANNELS || len == 0 || bytes >= 1 << 30 {
        return false;
    }
    let base = ch(n);
    w32(base + CH_MUX, 0);
    w32(base + CH_CSR, CH_CSR_DONE); // clear a previous DONE
    w32(base + CH_ES, CH_ES_ERR);
    w32(base + CH_INT, 1);
    w32(base + TCD_SADDR, src.as_ptr() as u32);
    w16(base + TCD_SOFF, 4);
    w16(base + TCD_ATTR, (SIZE_4_BYTES << ATTR_SSIZE_SHIFT) | SIZE_4_BYTES);
    w32(base + TCD_NBYTES, bytes);
    w32(base + TCD_SLAST, 0);
    w32(base + TCD_DADDR, dst.as_mut_ptr() as u32);
    w16(base + TCD_DOFF, 4);
    w16(base + TCD_CITER, 1);
    w32(base + TCD_DLAST_SGA, 0);
    w16(base + TCD_BITER, 1);
    w16(base + TCD_CSR, CSR_DREQ | CSR_START);
    for _ in 0..4_000_000u32 {
        let csr = r32(base + CH_CSR);
        if r32(base + CH_ES) & CH_ES_ERR != 0 {
            return false;
        }
        if csr & CH_CSR_DONE != 0 {
            w32(base + CH_CSR, CH_CSR_DONE);
            return true;
        }
    }
    false
}

/// The channel's error status word, for a report.
pub fn error_status(n: usize) -> u32 {
    r32(ch(n) + CH_ES)
}
