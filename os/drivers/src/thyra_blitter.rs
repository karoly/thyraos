//! The ThyraOS SoC's blitter: rectangle fill and copy of 16-bit pixels
//! in DRAM, the first stage of its GPU. The gateware is
//! `lattice/soc/blitter.py` beside this repository.
//!
//! | register | offset | meaning |
//! | --- | --- | --- |
//! | `op` | `0x00` | bit 0 copy, bit 1 reverse (rows right to left), bit 2 upload (else fill), bit 3 source alone right to left |
//! | `dst` | `0x04` | byte address of the first destination pixel visited |
//! | `src` | `0x08` | byte address of the first source pixel visited |
//! | `dst_stride` | `0x0c` | signed byte step from one destination row to the next |
//! | `src_stride` | `0x10` | the same for the source |
//! | `width` | `0x14` | pixels per row |
//! | `height` | `0x18` | rows |
//! | `color` | `0x1c` | fill colour |
//! | `start` | `0x20` | write to begin |
//! | `status` | `0x24` | bit 0 busy |
//! | `cycles` | `0x28` | system clocks the last operation took |
//! | `scale` | `0x2c` | bits 7:0 destination pixels per source pixel, 15:8 rows per source row (0 = 1) |
//! | `ev_status`/`ev_pending`/`ev_enable` | `0x30`/`0x34`/`0x38` | LiteX events, bit 0 done |
//!
//! **Upload** reads the source over the system bus instead of from DRAM:
//! it is meant for the SoC's staging SRAM, where a CPU store costs a
//! cycle or two against some nine into DRAM. The CPU draws there and
//! the blitter moves the pixels, scaled up if asked, into DRAM.
//!
//! The hardware only walks: it never multiplies and never chooses a
//! direction. An overlapping copy whose destination lies above its
//! source in memory has to visit pixels last-to-first, or it overwrites
//! source pixels before reading them; [`Blitter::copy`] works that out
//! and hands the hardware the last pixel, negated strides and the
//! reverse bit.
//!
//! **Caches.** The blitter talks to the DRAM controller directly, past
//! every CPU cache. Pixels the CPU wrote before a blit are only safe if
//! its data cache writes through (it does on this SoC, which has no L2
//! for that reason); pixels the CPU reads after one are only fresh once
//! its data cache has been invalidated. Both are the caller's to know:
//! this driver moves pixels and says when they have landed.

use core::ptr::{read_volatile, write_volatile};

const OP: usize = 0x00;
const DST: usize = 0x04;
const SRC: usize = 0x08;
const DST_STRIDE: usize = 0x0c;
const SRC_STRIDE: usize = 0x10;
const WIDTH: usize = 0x14;
const HEIGHT: usize = 0x18;
const COLOR: usize = 0x1c;
const START: usize = 0x20;
const STATUS: usize = 0x24;
const CYCLES: usize = 0x28;
const SCALE: usize = 0x2c;
const EV_PENDING: usize = 0x34;
const EV_ENABLE: usize = 0x38;

const OP_COPY: u32 = 1 << 0;
const OP_REVERSE: u32 = 1 << 1;
const OP_UPLOAD: u32 = 1 << 2;
const OP_SRC_REVERSE: u32 = 1 << 3;
const STATUS_BUSY: u32 = 1 << 0;
const EV_DONE: u32 = 1 << 0;

/// One rectangle of 16-bit pixels: its top-left pixel's byte address
/// and the byte distance between rows (the pitch).
#[derive(Clone, Copy, Debug)]
pub struct Rect16 {
    pub addr: usize,
    pub pitch: usize,
}

pub struct Blitter {
    base: usize,
}

impl Blitter {
    /// # Safety
    /// `base` must be the blitter's CSR block, and every address later
    /// handed to it must be DRAM the caller owns: the hardware writes
    /// where it is told, past the kernel's memory claims.
    pub const unsafe fn new(base: usize) -> Self {
        Self { base }
    }

    #[inline]
    fn reg(&self, off: usize) -> *mut u32 {
        (self.base + off) as *mut u32
    }

    fn write(&self, off: usize, v: u32) {
        unsafe { write_volatile(self.reg(off), v) }
    }

    fn read(&self, off: usize) -> u32 {
        unsafe { read_volatile(self.reg(off)) }
    }

    pub fn busy(&self) -> bool {
        self.read(STATUS) & STATUS_BUSY != 0
    }

    /// System clocks the last operation took, start to landed.
    pub fn last_cycles(&self) -> u32 {
        self.read(CYCLES)
    }

    /// Spin until the current operation has landed in DRAM.
    pub fn wait(&self) {
        while self.busy() {
            core::hint::spin_loop();
        }
    }

    /// Fill `w` x `h` pixels of `dst` with `color`, and wait for it.
    pub fn fill(&self, dst: Rect16, w: u32, h: u32, color: u16) {
        self.fill_start(dst, w, h, color);
        self.wait();
    }

    /// [`fill`](Self::fill) without the wait at the end.
    pub fn fill_start(&self, dst: Rect16, w: u32, h: u32, color: u16) {
        self.wait();
        self.write(OP, 0);
        self.write(SCALE, 0);
        self.write(DST, dst.addr as u32);
        self.write(DST_STRIDE, dst.pitch as u32);
        self.write(WIDTH, w);
        self.write(HEIGHT, h);
        self.write(COLOR, color as u32);
        self.write(START, 1);
    }

    /// Copy `w` x `h` pixels from `src` to `dst`, and wait for it.
    /// Overlap is allowed in any direction, as with `memmove`, between
    /// rectangles of the same pitch (one surface scrolling into itself;
    /// rows wider than the pitch are not rectangles).
    pub fn copy(&self, dst: Rect16, src: Rect16, w: u32, h: u32) {
        self.copy_start(dst, src, w, h);
        self.wait();
    }

    /// [`copy`](Self::copy) without the wait at the end: the blitter
    /// works while the CPU gets on with something else, and the next
    /// operation (or [`wait`](Self::wait)) waits for it. A source pitch
    /// of 0 repeats one row into every destination row.
    ///
    /// Anything the CPU stored for the blitter to read must be in DRAM
    /// first; the `fence` here orders those stores before the start.
    pub fn copy_start(&self, dst: Rect16, src: Rect16, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.wait();
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        unsafe {
            core::arch::asm!("fence", options(nostack))
        };
        // Visiting order: first-to-last is safe whenever the destination
        // is not above the source in memory, because every write then
        // lands at or below a pixel already read. Otherwise go
        // last-to-first, which is the same argument mirrored.
        let (op, d0, s0, dstride, sstride) = if dst.addr <= src.addr {
            (OP_COPY, dst.addr, src.addr, dst.pitch as i32, src.pitch as i32)
        } else {
            let last = |r: Rect16| r.addr + (h as usize - 1) * r.pitch + (w as usize - 1) * 2;
            (OP_COPY | OP_REVERSE, last(dst), last(src), -(dst.pitch as i32), -(src.pitch as i32))
        };
        self.write(OP, op);
        self.write(SCALE, 0);
        self.write(DST, d0 as u32);
        self.write(SRC, s0 as u32);
        self.write(DST_STRIDE, dstride as u32);
        self.write(SRC_STRIDE, sstride as u32);
        self.write(WIDTH, w);
        self.write(HEIGHT, h);
        self.write(START, 1);
    }

    /// Start an upload: `w` x `h` destination pixels from `src` on the
    /// system bus (the staging SRAM), each source pixel repeated
    /// `scale_x` times across and each source row `scale_y` times down,
    /// so the source is (w / scale_x) x (h / scale_y). Does not wait.
    ///
    /// No overlap to worry about: source and destination are different
    /// memories. The `fence` puts the CPU's stores into the staging SRAM
    /// ahead of the start.
    pub fn upload_start(&self, dst: Rect16, src: Rect16, w: u32, h: u32, scale_x: u32, scale_y: u32) {
        self.upload_op(OP_UPLOAD, dst, src.addr, src.pitch as i32, w, h, scale_x, scale_y);
    }

    /// [`upload_start`](Self::upload_start) with the source rotated
    /// 180 degrees: its last pixel lands top-left. `src` is the source
    /// as stored, top-left first; the hardware walks it backwards.
    pub fn upload_rotated_start(&self, dst: Rect16, src: Rect16, w: u32, h: u32, scale_x: u32, scale_y: u32) {
        let (sx, sy) = (scale_x.max(1), scale_y.max(1));
        let (sw, sh) = ((w + sx - 1) / sx, (h + sy - 1) / sy);
        if sw == 0 || sh == 0 {
            return;
        }
        let last = src.addr + (sh as usize - 1) * src.pitch + (sw as usize - 1) * 2;
        self.upload_op(OP_UPLOAD | OP_SRC_REVERSE, dst, last, -(src.pitch as i32), w, h, scale_x, scale_y);
    }

    #[allow(clippy::too_many_arguments)]
    fn upload_op(&self, op: u32, dst: Rect16, src: usize, src_pitch: i32, w: u32, h: u32, scale_x: u32, scale_y: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.wait();
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        unsafe {
            core::arch::asm!("fence", options(nostack))
        };
        self.write(OP, op);
        self.write(SCALE, (scale_y.min(255) << 8) | scale_x.min(255));
        self.write(DST, dst.addr as u32);
        self.write(SRC, src as u32);
        self.write(DST_STRIDE, dst.pitch as u32);
        self.write(SRC_STRIDE, src_pitch as u32);
        self.write(WIDTH, w);
        self.write(HEIGHT, h);
        self.write(START, 1);
    }

    /// Raise the interrupt line when an operation completes.
    pub fn enable_done_interrupt(&self) {
        self.write(EV_ENABLE, EV_DONE);
    }

    /// Acknowledge a completion interrupt.
    pub fn ack_done(&self) {
        self.write(EV_PENDING, EV_DONE);
    }
}
