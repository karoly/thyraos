//! XMC4700 clock bring-up: boot clock → 144 MHz from the PLL.
//!
//! Mirrors the sequence in Infineon's `system_XMC4700.c` (the only
//! trustworthy source for this dance): power up the PLL, start the 12 MHz
//! crystal, enter prescaler mode, program N/P, relock, leave bypass, set
//! the dividers, then *step* the K2 divider 24 → 48 → 72 → 96 → 120 → 144
//! MHz so the supply never sees a single large jump.
//!
//! Every wait is bounded; any timeout returns `None` and the caller stays
//! on the boot clock rather than hanging with a dead console.

use core::ptr::{read_volatile, write_volatile};

const SCU_CLK: usize = 0x5000_4600;
const SYSCLKCR: usize = SCU_CLK + 0x0C;
const CPUCLKCR: usize = SCU_CLK + 0x10;
const PBCLKCR: usize = SCU_CLK + 0x14;
const CCUCLKCR: usize = SCU_CLK + 0x20;
const SLEEPCR: usize = SCU_CLK + 0x30;

const SCU_OSC: usize = 0x5000_4700;
const OSCHPCTRL: usize = SCU_OSC + 0x04;

const SCU_PLL: usize = 0x5000_4710;
const PLLSTAT: usize = SCU_PLL + 0x00;
const PLLCON0: usize = SCU_PLL + 0x04;
const PLLCON1: usize = SCU_PLL + 0x08;
const PLLCON2: usize = SCU_PLL + 0x0C;

const FLASH0_FCON: usize = 0x5800_1000 + 0x1014;

// PLLCON0 bits
const VCOBYP: u32 = 1 << 0;
const VCOPWD: u32 = 1 << 1;
const FINDIS: u32 = 1 << 4;
const OSCDISCDIS: u32 = 1 << 6;
const PLLPWD: u32 = 1 << 16;
const OSCRES: u32 = 1 << 17;
const RESLD: u32 = 1 << 18;

// PLLSTAT bits
const ST_VCOBYST: u32 = 1 << 0;
const ST_VCOLOCK: u32 = 1 << 2;
const ST_K2RDY: u32 = 1 << 5;
const ST_PLLLV: u32 = 1 << 7;
const ST_PLLHV: u32 = 1 << 8;
const ST_PLLSP: u32 = 1 << 9;
const OSC_USABLE: u32 = ST_PLLLV | ST_PLLHV | ST_PLLSP;

/// Relax Kit crystal.
const OSCHP_HZ: u32 = 12_000_000;
/// OSCHPCTRL.OSCVAL reference (RM: f_OSC / 2.5 MHz - 1).
const FOSCREF: u32 = 2_500_000;

// fVCO = (12 MHz / (PDIV+1)) * (NDIV+1) = 6 MHz * 48 = 288 MHz
const PLL_PDIV: u32 = 1;
const PLL_NDIV: u32 = 47;
const VCO_HZ: u32 = (OSCHP_HZ / (PLL_PDIV + 1)) * (PLL_NDIV + 1);

/// Final CPU/bus clock: fSYS = fPLL / (SYSDIV+1) = 288 / 2.
pub const CPU_HZ: u32 = 144_000_000;

fn spin(n: u32) {
    for _ in 0..n {
        core::hint::spin_loop();
    }
}

fn wait_set(addr: usize, mask: u32) -> bool {
    for _ in 0..5_000_000 {
        if unsafe { read_volatile(addr as *const u32) } & mask == mask {
            return true;
        }
    }
    false
}

fn wait_clear(addr: usize, mask: u32) -> bool {
    for _ in 0..5_000_000 {
        if unsafe { read_volatile(addr as *const u32) } & mask == 0 {
            return true;
        }
    }
    false
}

fn set_k2(k2: u32) -> bool {
    unsafe {
        write_volatile(
            PLLCON1 as *mut u32,
            (PLL_NDIV << 8) | (k2 << 16) | (PLL_PDIV << 24),
        );
    }
    let ok = wait_set(PLLSTAT, ST_K2RDY);
    spin(20_000); // settle at this step before the next
    ok
}

/// Switch to 144 MHz. Returns the achieved CPU clock, or `None` if any
/// step timed out (caller keeps the boot clock).
pub fn init() -> Option<u32> {
    unsafe {
        // Flash needs 4 wait states above 120 MHz; set before speeding up.
        let fcon = read_volatile(FLASH0_FCON as *const u32);
        write_volatile(FLASH0_FCON as *mut u32, (fcon & !0xF) | 4);

        // Power up VCO and PLL.
        let c0 = read_volatile(PLLCON0 as *const u32);
        write_volatile(PLLCON0 as *mut u32, c0 & !(VCOPWD | PLLPWD));

        // Start the external crystal and select it as the PLL input.
        let osc = read_volatile(OSCHPCTRL as *const u32);
        write_volatile(
            OSCHPCTRL as *mut u32,
            (osc & !((0xF << 4) | (0xFFFF << 16))) | (((OSCHP_HZ / FOSCREF) - 1) << 16),
        );
        write_volatile(PLLCON2 as *mut u32, 0); // PINSEL = OSC_HP
        let c0 = read_volatile(PLLCON0 as *const u32);
        write_volatile(PLLCON0 as *mut u32, c0 & !OSCRES); // restart OSC watchdog
        if !wait_set(PLLSTAT, OSC_USABLE) {
            return None;
        }

        // Prescaler mode while we reprogram the dividers.
        let c0 = read_volatile(PLLCON0 as *const u32);
        write_volatile(PLLCON0 as *mut u32, c0 | VCOBYP);
        if !wait_set(PLLSTAT, ST_VCOBYST) {
            return None;
        }
        let c0 = read_volatile(PLLCON0 as *const u32);
        write_volatile(PLLCON0 as *mut u32, c0 | FINDIS); // disconnect input

        // N/P plus the first (lowest) K2 step.
        write_volatile(
            PLLCON1 as *mut u32,
            (PLL_NDIV << 8) | (((VCO_HZ / 24_000_000) - 1) << 16) | (PLL_PDIV << 24),
        );

        let c0 = read_volatile(PLLCON0 as *const u32);
        write_volatile(PLLCON0 as *mut u32, c0 | OSCDISCDIS);
        let c0 = read_volatile(PLLCON0 as *const u32);
        write_volatile(PLLCON0 as *mut u32, c0 & !FINDIS); // reconnect input
        let c0 = read_volatile(PLLCON0 as *const u32);
        write_volatile(PLLCON0 as *mut u32, c0 | RESLD); // restart lock detect
        if !wait_set(PLLSTAT, ST_VCOLOCK) {
            return None;
        }

        // Leave prescaler mode: the PLL now drives fPLL.
        let c0 = read_volatile(PLLCON0 as *const u32);
        write_volatile(PLLCON0 as *mut u32, c0 & !VCOBYP);
        if !wait_clear(PLLSTAT, ST_VCOBYST) {
            return None;
        }

        // Dividers before the final speed: SYSDIV=1 (fSYS = fPLL/2),
        // SYSSEL=PLL; CPU/PB/CCU undivided.
        write_volatile(SYSCLKCR as *mut u32, 0x0001_0001);
        write_volatile(PBCLKCR as *mut u32, 0);
        write_volatile(CPUCLKCR as *mut u32, 0);
        write_volatile(CCUCLKCR as *mut u32, 0);

        // Keep the PLL driving the system during sleep (SLEEPCR.SYSSEL=1).
        // The reset default switches to fOFI on WFI, which stops SysTick
        // dead: the kernel idles into a sleep it can never be woken from.
        // Infineon's own system file never touches this, because their
        // examples don't sleep. ETH0CR (bit 18) is the same trap one
        // field over: by default the ethernet clock GATES during WFI,
        // so with an idling kernel the MAC's DMA freezes mid-burst and
        // every frame dies in the RX FIFO while the MAC's own counters
        // (on the PHY-supplied RMII clock) keep counting. Found on
        // silicon by exactly that signature.
        //
        // CCUCR (bit 20) is the third instance of the same trap, and
        // the most deceptive: with it clear the CCU4 and CCU8 clocks
        // stop on every WFI, so a PWM freezes at whatever level it had
        // until the next interrupt wakes the core. Frozen high is a
        // full-brightness flash of up to a tick. It reads as an LED
        // that blinks brightly at low duty, and no busy-polling
        // measurement can ever see it, because measuring keeps the
        // core awake and the clock running. Bit-banging the same PWM
        // with interrupts off was steady, which is what finally
        // pointed here.
        write_volatile(SLEEPCR as *mut u32, 1 | 1 << 18 | 1 << 20);

        let c0 = read_volatile(PLLCON0 as *const u32);
        write_volatile(PLLCON0 as *mut u32, c0 & !OSCDISCDIS);

        // Step up: 48 → 72 → 96 → 120 → 144 MHz.
        for target in [48_000_000u32, 72_000_000, 96_000_000, 120_000_000] {
            if !set_k2((VCO_HZ / target) - 1) {
                return None;
            }
        }
        if !set_k2((VCO_HZ / (CPU_HZ * 2)) - 1) {
            return None;
        }
    }
    Some(CPU_HZ)
}
