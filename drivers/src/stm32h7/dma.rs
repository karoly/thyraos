//! DMA1 memory-to-memory transfers (stream 0, polled).
//!
//! The first driver that faces the D-cache honestly: `copy_words` cleans
//! the source and invalidates the destination itself, so callers get
//! coherent results without knowing the dance. DMA1 cannot reach DTCM —
//! use AXI/D2/D3 SRAM buffers.

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

// Cortex-M7 cache maintenance, inline: this driver only ever runs on an
// STM32H7, and depending on the arch crate for it would pull Cortex-M
// assembly into every build of this crate — including Cortex-A targets,
// which share `target_arch = "arm"` and cannot be told apart by cfg.
const SCB_DCCMVAC: usize = 0xE000_EF68; // clean by address
const SCB_DCIMVAC: usize = 0xE000_EF5C; // invalidate by address
const CACHE_LINE: usize = 32;

// The drivers crate is compiled for every target ThyraOS supports, so
// the barriers are cfg-gated: RISC-V has no `dsb`, and this driver only
// ever runs on an STM32H7 anyway.
#[cfg(target_arch = "arm")]
fn barrier() {
    unsafe {
        core::arch::asm!("dsb sy", "isb sy");
    }
}

#[cfg(not(target_arch = "arm"))]
fn barrier() {}

fn dcache_clean(addr: usize, len: usize) {
    barrier();
    let mut a = addr & !(CACHE_LINE - 1);
    while a < addr + len {
        unsafe { write_volatile(SCB_DCCMVAC as *mut u32, a as u32) };
        a += CACHE_LINE;
    }
    barrier();
}

fn dcache_invalidate(addr: usize, len: usize) {
    barrier();
    let mut a = addr & !(CACHE_LINE - 1);
    while a < addr + len {
        unsafe { write_volatile(SCB_DCIMVAC as *mut u32, a as u32) };
        a += CACHE_LINE;
    }
    barrier();
}

const DMA1: usize = 0x4002_0000;
const LISR: usize = DMA1 + 0x00;
const LIFCR: usize = DMA1 + 0x08;
const S0CR: usize = DMA1 + 0x10;
const S0NDTR: usize = DMA1 + 0x14;
const S0PAR: usize = DMA1 + 0x18;
const S0M0AR: usize = DMA1 + 0x1C;

const CR_EN: u32 = 1 << 0;
const CR_DIR_M2M: u32 = 0b10 << 6;
const CR_MINC: u32 = 1 << 10;
const CR_PINC: u32 = 1 << 9;
const CR_SIZE32: u32 = (0b10 << 11) | (0b10 << 13); // PSIZE|MSIZE = word
const LISR_TCIF0: u32 = 1 << 5;

pub struct Dma(());

impl Dma {
    pub fn new() -> Dma {
        rcc::enable(0x5802_4400 + 0xD8, 0); // AHB1ENR.DMA1EN
        Dma(())
    }

    /// Copy `words` 32-bit words from `src` to `dst`. Caller handles cache
    /// maintenance and ensures both buffers are DMA-reachable.
    ///
    /// # Safety
    /// `src`/`dst` must be valid for `words * 4` bytes and non-overlapping.
    pub unsafe fn copy_words(&mut self, src: *const u32, dst: *mut u32, words: usize) -> bool {
        dcache_clean(src as usize, words * 4);
        dcache_clean(dst as usize, words * 4);
        write_volatile(S0CR as *mut u32, 0);
        while read_volatile(S0CR as *const u32) & CR_EN != 0 {}
        write_volatile(LIFCR as *mut u32, 0x3D); // clear stream 0 flags
        write_volatile(S0PAR as *mut u32, src as u32);
        write_volatile(S0M0AR as *mut u32, dst as u32);
        write_volatile(S0NDTR as *mut u32, words as u32);
        write_volatile(
            S0CR as *mut u32,
            CR_DIR_M2M | CR_MINC | CR_PINC | CR_SIZE32 | CR_EN,
        );
        for _ in 0..10_000_000 {
            if read_volatile(LISR as *const u32) & LISR_TCIF0 != 0 {
                dcache_invalidate(dst as usize, words * 4);
                return true;
            }
        }
        false
    }
}
