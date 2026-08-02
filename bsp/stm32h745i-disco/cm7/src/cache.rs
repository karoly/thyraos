//! Cortex-M7 cache enable, preceded by the MPU groundwork that keeps the
//! cross-core IPC honest: SRAM3 (log ring + channels, also written by the
//! cache-less CM4) is mapped normal non-cacheable, so neither core ever
//! sees stale lines. DTCM (this image's data/stacks) bypasses the cache by
//! architecture, and peripherals stay Device memory via the background map.

use core::ptr::{read_volatile, write_volatile};

const MPU_CTRL: usize = 0xE000_ED94;
const MPU_RNR: usize = 0xE000_ED98;
const MPU_RBAR: usize = 0xE000_ED9C;
const MPU_RASR: usize = 0xE000_EDA0;
const CTRL_ENABLE_PRIVDEF: u32 = 1 | (1 << 2);

const SCB_CCR: usize = 0xE000_ED14;
const SCB_CSSELR: usize = 0xE000_ED84;
const SCB_CCSIDR: usize = 0xE000_ED80;
const SCB_ICIALLU: usize = 0xE000_EF50;
const SCB_DCISW: usize = 0xE000_EF60;
const CCR_DC: u32 = 1 << 16;
const CCR_IC: u32 = 1 << 17;

fn barriers() {
    unsafe {
        core::arch::asm!("dsb", "isb");
    }
}

/// MPU region 0: SRAM3 (32 KiB at 0x3004_0000) as normal non-cacheable
/// (TEX=001, C=B=0), full access. Regions 1+ are reserved for the
/// per-task stack guards.
fn mpu_uncache_sram3() {
    unsafe {
        write_volatile(MPU_RNR as *mut u32, 0);
        write_volatile(MPU_RBAR as *mut u32, 0x3004_0000);
        // ENABLE | SIZE=14 (2^15 = 32K) | AP=full | TEX=001
        write_volatile(
            MPU_RASR as *mut u32,
            1 | (14 << 1) | (0b011 << 24) | (0b001 << 19),
        );
        write_volatile(MPU_CTRL as *mut u32, CTRL_ENABLE_PRIVDEF);
    }
    barriers();
}

pub fn enable() {
    mpu_uncache_sram3();
    unsafe {
        // I-cache: invalidate, enable.
        write_volatile(SCB_ICIALLU as *mut u32, 0);
        barriers();
        write_volatile(SCB_CCR as *mut u32, read_volatile(SCB_CCR as *const u32) | CCR_IC);
        barriers();

        // D-cache: invalidate all sets/ways, enable.
        write_volatile(SCB_CSSELR as *mut u32, 0);
        barriers();
        let ccsidr = read_volatile(SCB_CCSIDR as *const u32);
        let sets = (ccsidr >> 13) & 0x7fff;
        let ways = (ccsidr >> 3) & 0x3ff;
        for s in 0..=sets {
            for w in 0..=ways {
                write_volatile(SCB_DCISW as *mut u32, (w << 30) | (s << 5));
            }
        }
        barriers();
        write_volatile(SCB_CCR as *mut u32, read_volatile(SCB_CCR as *const u32) | CCR_DC);
        barriers();
    }
}
