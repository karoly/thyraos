//! STM32H745 clock bring-up: 64 MHz HSI boot clocks → 400 MHz from PLL1.
//!
//! Sequence (RM0399): supply config (direct SMPS on the DISCO) → VOS1 →
//! flash wait states → bus prescalers → PLL1 (HSI/8 ×100 /2 = 400 MHz) →
//! switch. Every wait is bounded; any timeout falls back to staying on
//! HSI so a wrong assumption degrades to a slow boot instead of a hang.
//!
//! The CM4's resulting clock (HCLK = 200 MHz) is published at a fixed
//! shared-SRAM slot before the log-ring handshake releases the CM4, so it
//! always programs its SysTick against the real frequency.

use core::ptr::{read_volatile, write_volatile};

const RCC: usize = 0x5802_4400;
const RCC_CR: usize = RCC + 0x00;
const RCC_CFGR: usize = RCC + 0x10;
const RCC_D1CFGR: usize = RCC + 0x18;
const RCC_D2CFGR: usize = RCC + 0x1C;
const RCC_D3CFGR: usize = RCC + 0x20;
const RCC_PLLCKSELR: usize = RCC + 0x28;
const RCC_PLLCFGR: usize = RCC + 0x2C;
const RCC_PLL1DIVR: usize = RCC + 0x30;

const CR_PLL1ON: u32 = 1 << 24;
const CR_PLL1RDY: u32 = 1 << 25;

const PWR: usize = 0x5802_4800;
const PWR_CSR1: usize = PWR + 0x04;
const PWR_CR3: usize = PWR + 0x0C;
const PWR_D3CR: usize = PWR + 0x18;

const CR3_SMPSEN: u32 = 1 << 2;
const CSR1_ACTVOSRDY: u32 = 1 << 13;
const D3CR_VOS1: u32 = 0b11 << 14;
const D3CR_VOSRDY: u32 = 1 << 13;

const FLASH_ACR: usize = 0x5200_2000;

pub struct Clocks {
    pub cpu_hz: u32,
    pub pclk1_hz: u32,
    pub cm4_hz: u32,
}

const BOOT: Clocks = Clocks {
    cpu_hz: 64_000_000,
    pclk1_hz: 64_000_000,
    cm4_hz: 64_000_000,
};

const TARGET: Clocks = Clocks {
    cpu_hz: 400_000_000,  // sys / D1CPRE(1)
    pclk1_hz: 100_000_000, // hclk(200) / D2PPRE1(2) — USART3 kernel clock
    cm4_hz: 200_000_000,  // hclk = sys / HPRE(2)
};

fn wait(addr: usize, mask: u32) -> bool {
    for _ in 0..2_000_000 {
        if unsafe { read_volatile(addr as *const u32) } & mask == mask {
            return true;
        }
    }
    false
}

pub fn init() -> Clocks {
    unsafe {
        // Supply: the H745I-DISCO powers VCORE from the direct SMPS. This
        // must be committed before any VOS change; a mismatch shows up as
        // ACTVOSRDY never rising, which the bounded wait converts into a
        // clean HSI fallback.
        write_volatile(PWR_CR3 as *mut u32, CR3_SMPSEN);
        if !wait(PWR_CSR1, CSR1_ACTVOSRDY) {
            return BOOT;
        }

        // VOS1: up to 400 MHz CPU / 200 MHz buses.
        let d3 = read_volatile(PWR_D3CR as *const u32);
        write_volatile(PWR_D3CR as *mut u32, d3 | D3CR_VOS1);
        if !wait(PWR_D3CR, D3CR_VOSRDY) {
            return BOOT;
        }

        // Flash: 2 wait states + programming delay for 200 MHz AXI.
        write_volatile(FLASH_ACR as *mut u32, 0x22);
        while read_volatile(FLASH_ACR as *const u32) & 0x3f != 0x22 {}

        // Prescalers before the switch (harmlessly slow while still on
        // HSI): D1CPRE /1, HPRE /2, all APB /2.
        write_volatile(RCC_D1CFGR as *mut u32, 0b1000 | (0b100 << 4));
        write_volatile(RCC_D2CFGR as *mut u32, (0b100 << 4) | (0b100 << 8));
        write_volatile(RCC_D3CFGR as *mut u32, 0b100 << 4);

        // PLL1: HSI(64) / DIVM1(8) = 8 MHz ref (range 8-16), ×100 =
        // 800 MHz VCO (wide range), /2 = 400 MHz on the P output. The Q
        // output runs at VCO/8 = 100 MHz for SDMMC's kernel clock
        // (D1CCIPR.SDMMCSEL resets to pll1_q).
        write_volatile(RCC_PLLCKSELR as *mut u32, 8 << 4); // DIVM1=8, src=HSI
        write_volatile(RCC_PLLCFGR as *mut u32, (0b11 << 2) | (1 << 16) | (1 << 17)); // RGE 8-16, DIVP1EN, DIVQ1EN
        write_volatile(
            RCC_PLL1DIVR as *mut u32,
            (100 - 1) | ((2 - 1) << 9) | ((8 - 1) << 16) | ((2 - 1) << 24),
        );
        let cr = read_volatile(RCC_CR as *const u32);
        write_volatile(RCC_CR as *mut u32, cr | CR_PLL1ON);
        if !wait(RCC_CR, CR_PLL1RDY) {
            return BOOT;
        }

        // Switch sys_ck to PLL1 and confirm.
        write_volatile(RCC_CFGR as *mut u32, 0b011);
        for _ in 0..2_000_000 {
            if (read_volatile(RCC_CFGR as *const u32) >> 3) & 0b111 == 0b011 {
                return TARGET;
            }
        }
        BOOT
    }
}
