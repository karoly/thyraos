//! DMA2D, the 2D blitter (RM0399 ch. 20): rectangle fills and copies
//! into the LTDC's framebuffer without the CPU touching SDRAM once per
//! pixel. Register-to-memory and memory-to-memory only; pixel-format
//! conversion and blending stay off until something needs them.

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const DMA2D: usize = 0x5200_1000;
const CR: usize = DMA2D + 0x00;
const ISR: usize = DMA2D + 0x04;
const IFCR: usize = DMA2D + 0x08;
const FGMAR: usize = DMA2D + 0x0C;
const FGOR: usize = DMA2D + 0x10;
const FGPFCCR: usize = DMA2D + 0x1C;
const OPFCCR: usize = DMA2D + 0x34;
const OCOLR: usize = DMA2D + 0x38;
const OMAR: usize = DMA2D + 0x3C;
const OOR: usize = DMA2D + 0x40;
const NLR: usize = DMA2D + 0x44;

const CR_START: u32 = 1 << 0;
const MODE_M2M: u32 = 0b00 << 16;
const MODE_R2M: u32 = 0b11 << 16;
const ISR_TCIF: u32 = 1 << 1;
const PF_RGB565: u32 = 0b010;

fn reg(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}

fn set(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

fn run(mode: u32) -> bool {
    set(IFCR, 0x3F); // clear every stale flag
    set(CR, mode | CR_START);
    for _ in 0..4_000_000 {
        if reg(ISR) & ISR_TCIF != 0 {
            return true;
        }
    }
    false
}

/// Fill a `w` x `h` rectangle at `dst` (RGB565, `pitch_px` pixels per
/// line in the surrounding buffer) with one color. Blocking; a full
/// 480x272 frame is under a millisecond.
pub fn fill_rgb565(dst: usize, pitch_px: u32, w: u32, h: u32, color: u16) -> bool {
    rcc::enable(rcc::AHB3ENR, 4); // DMA2DEN
    set(OPFCCR, PF_RGB565);
    set(OCOLR, color as u32);
    set(OMAR, dst as u32);
    set(OOR, pitch_px - w);
    set(NLR, (w << 16) | h);
    run(MODE_R2M)
}

/// Copy a `w` x `h` RGB565 rectangle between same-format buffers.
pub fn copy_rgb565(src: usize, src_pitch_px: u32, dst: usize, dst_pitch_px: u32, w: u32, h: u32) -> bool {
    rcc::enable(rcc::AHB3ENR, 4);
    set(FGMAR, src as u32);
    set(FGOR, src_pitch_px - w);
    set(FGPFCCR, PF_RGB565);
    set(OPFCCR, PF_RGB565);
    set(OMAR, dst as u32);
    set(OOR, dst_pitch_px - w);
    set(NLR, (w << 16) | h);
    run(MODE_M2M)
}
