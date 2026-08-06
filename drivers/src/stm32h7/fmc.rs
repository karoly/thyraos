//! FMC SDRAM controller (RM0399 ch. 23), for the DISCO's soldered
//! MT48LC4M32B2: 128 Mbit x32 on bank 2, wired 16 bits wide, so 8 MB
//! appear at `0xD000_0000`.
//!
//! Bank 2 has a register quirk that silently bricks a naive port: the
//! fields every bank shares (SDCLK, RBURST, RPIPE in SDCR; TRC, TRP in
//! SDTR) live only in the BANK 1 registers, and writing them to the
//! bank 2 copies does nothing. ST's HAL splits the writes exactly this
//! way (`FMC_SDRAM_Init` in `stm32h7xx_ll_fmc.c`), and so does this.
//!
//! Configuration follows ST's BSP for this exact board: SDCLK =
//! fmc_ker_ck / 2 = 100 MHz (the kernel mux resets to rcc_hclk3),
//! CAS 3, and the JEDEC bring-up sequence: clock enable, >= 100 us,
//! precharge-all, 8 auto-refreshes, load mode register, refresh timer.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::dt::PinRef;

use super::{gpio, rcc};

const FMC: usize = 0x5200_4000;
const BCR1: usize = FMC + 0x000;
const SDCR1: usize = FMC + 0x140;
const SDCR2: usize = FMC + 0x144;
const SDTR1: usize = FMC + 0x148;
const SDTR2: usize = FMC + 0x14C;
const SDCMR: usize = FMC + 0x150;
const SDRTR: usize = FMC + 0x154;

/// BCR1.FMCEN gates the whole controller, every bank type at once.
const BCR1_FMCEN: u32 = 1 << 31;

// SDCMR command modes; CTB2 targets bank 2.
const CMD_CLK_ENABLE: u32 = 0b001;
const CMD_PALL: u32 = 0b010;
const CMD_AUTO_REFRESH: u32 = 0b011;
const CMD_LOAD_MODE: u32 = 0b100;
const CMD_CTB2: u32 = 1 << 3;

/// SDRAM mode register: burst length 1, sequential, CAS 3, standard
/// operation, single-location writes. Bit values from the MT48LC4M32B2
/// datasheet (mirrored in ST's component driver).
const MODE_REGISTER: u32 = 0x230;

/// SDRTR count: 64 ms / 4096 rows at 100 MHz is 1562 cycles; minus the
/// mandated margin of 20 gives 1542, and ST/Zephyr ship 1539 (0x603)
/// for this board. Smaller only refreshes more often.
const REFRESH_COUNT: u32 = 1539;

fn reg(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}

fn set(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

/// Bring up the bank 2 SDRAM: route `pins` (the board's 38-line
/// `SDRAM_PINS` array), program control and timing, run the JEDEC
/// init sequence. `delay` must burn at least 100 us; it runs once,
/// between clock-enable and precharge, while the device powers up.
///
/// After this returns, the region is plain memory: no handle, no
/// state, just addresses.
pub fn init_sdram_bank2(pins: &[PinRef], delay: impl FnOnce()) {
    rcc::enable(rcc::AHB3ENR, 12); // FMCEN: bus clock for the controller
    for p in pins {
        let pin = gpio::Pin::from_ref(*p);
        pin.very_high_speed(); // 100 MHz SDCLK wants real slew
        pin.pull_up(); // matches ST's BSP routing
        pin.into_alternate(p.af);
    }

    // Control. Shared fields to bank 1's register: SDCLK = /2 (0b10),
    // RBURST on, RPIPE 0. Bank 2's own: NC = 8 columns (0b00), NR = 12
    // rows (0b01), MWID = 16 bits (0b01), NB = 4 banks, CAS = 3.
    set(SDCR1, (reg(SDCR1) & !0x7C00) | (0b10 << 10) | (1 << 12));
    set(SDCR2, (0b01 << 2) | (0b01 << 4) | (1 << 6) | (0b11 << 7));

    // Timing, in SDCLK cycles, fields N-1 encoded (BSP values for this
    // chip at 100 MHz). Shared to bank 1: TRC = 7, TRP = 2. Bank 2:
    // TMRD = 2, TXSR = 7, TRAS = 4, TWR = 2, TRCD = 2.
    set(SDTR1, (reg(SDTR1) & !0x0070_F000) | (6 << 12) | (1 << 20));
    set(SDTR2, 1 | (6 << 4) | (3 << 8) | (1 << 16) | (1 << 24));

    set(BCR1, reg(BCR1) | BCR1_FMCEN);

    // JEDEC power-up. The controller executes each command as written;
    // ST's HAL does not poll between them either.
    set(SDCMR, CMD_CLK_ENABLE | CMD_CTB2);
    delay();
    set(SDCMR, CMD_PALL | CMD_CTB2);
    set(SDCMR, CMD_AUTO_REFRESH | CMD_CTB2 | ((8 - 1) << 5));
    set(SDCMR, CMD_LOAD_MODE | CMD_CTB2 | (MODE_REGISTER << 9));
    set(SDRTR, REFRESH_COUNT << 1);
}
