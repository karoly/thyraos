//! LTDC, the parallel-RGB display controller (RM0399 ch. 33), driving
//! the DISCO's RK043FN48H 480x272 panel from a framebuffer in SDRAM.
//!
//! One RGB565 layer, no interrupts: the controller free-runs and the
//! interesting failure modes are visible in two status registers,
//! which [`line_counter`] and [`underrun`] expose so a shell command
//! can prove the panel is being scanned without anyone looking at it.
//!
//! The pixel clock is PLL3's R output; the LTDC has no kernel-clock
//! mux, so PLL3 is programmed here. All three PLLs share one source
//! (our tree feeds them HSI), so the reference is HSI 64 / M8 = 8 MHz,
//! then x100 / 83 = 9.64 MHz: the frequency ST's BSP reaches from HSE.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::dt::PinRef;

use super::{gpio, rcc};

const LTDC: usize = 0x5000_1000;
const SSCR: usize = LTDC + 0x08;
const BPCR: usize = LTDC + 0x0C;
const AWCR: usize = LTDC + 0x10;
const TWCR: usize = LTDC + 0x14;
const GCR: usize = LTDC + 0x18;
const SRCR: usize = LTDC + 0x24;
const BCCR: usize = LTDC + 0x2C;
const ISR: usize = LTDC + 0x38;
const CPSR: usize = LTDC + 0x44;

// Layer 1 block at +0x84.
const L1CR: usize = LTDC + 0x84;
const L1WHPCR: usize = LTDC + 0x88;
const L1WVPCR: usize = LTDC + 0x8C;
const L1PFCR: usize = LTDC + 0x94;
const L1CACR: usize = LTDC + 0x98;
const L1BFCR: usize = LTDC + 0xA0;
const L1CFBAR: usize = LTDC + 0xAC;
const L1CFBLR: usize = LTDC + 0xB0;
const L1CFBLNR: usize = LTDC + 0xB4;

const GCR_LTDCEN: u32 = 1 << 0;
/// ISR.FUIF: the layer FIFO ran dry mid-scan, pixels were invented.
const ISR_FUIF: u32 = 1 << 1;

const RCC_CR: usize = 0x5802_4400;
const RCC_PLLCKSELR: usize = 0x5802_4400 + 0x28;
const RCC_PLLCFGR: usize = 0x5802_4400 + 0x2C;
const RCC_PLL3DIVR: usize = 0x5802_4400 + 0x40;
const CR_PLL3ON: u32 = 1 << 28;
const CR_PLL3RDY: u32 = 1 << 29;

/// Panel geometry and blanking, in pixel clocks / lines.
pub struct Timings {
    pub width: u32,
    pub height: u32,
    pub hsync: u32,
    pub hbp: u32,
    pub hfp: u32,
    pub vsync: u32,
    pub vbp: u32,
    pub vfp: u32,
}

fn reg(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}

fn set(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

/// Start PLL3 for the pixel clock. Fields untouched elsewhere in the
/// tree: clocks.rs owns PLL1, nothing owns PLL3.
fn pll3_9_64_mhz() -> bool {
    set(RCC_PLLCKSELR, (reg(RCC_PLLCKSELR) & !(0x3F << 20)) | (8 << 20)); // DIVM3 = 8
    // PLL3RGE = 8-16 MHz reference, DIVR3EN; medium VCO stays off
    // (wide range covers 800 MHz).
    set(RCC_PLLCFGR, reg(RCC_PLLCFGR) | (0b11 << 10) | (1 << 24));
    set(
        RCC_PLL3DIVR,
        (100 - 1) | ((2 - 1) << 9) | ((2 - 1) << 16) | ((83 - 1) << 24),
    );
    set(RCC_CR, reg(RCC_CR) | CR_PLL3ON);
    for _ in 0..2_000_000 {
        if reg(RCC_CR) & CR_PLL3RDY != 0 {
            return true;
        }
    }
    false
}

/// Bring the panel up: pixel clock, the 28 RGB lines, sync geometry,
/// one full-screen RGB565 layer scanning out of `fb`, display-enable
/// GPIO high. Returns false if PLL3 never locked (the one precondition
/// that cannot be read back after the fact).
///
/// `fb` must hold `width * height` little-endian RGB565 pixels and
/// stay allocated forever: the controller reads it 60 times a second
/// from then on.
pub fn init_rgb565(pins: &[PinRef], disp: PinRef, t: &Timings, fb: usize) -> bool {
    if !pll3_9_64_mhz() {
        return false;
    }
    rcc::enable(rcc::APB3ENR, 3); // LTDCEN
    for p in pins {
        let pin = gpio::Pin::from_ref(*p);
        pin.very_high_speed();
        pin.into_alternate(p.af);
    }

    // Sync geometry: each register holds a cumulative count minus one,
    // sync width first, porches and active area stacked on top.
    let (hs, vs) = (t.hsync, t.vsync);
    let (hb, vb) = (hs + t.hbp, vs + t.vbp);
    let (ha, va) = (hb + t.width, vb + t.height);
    let (htot, vtot) = (ha + t.hfp, va + t.vfp);
    set(SSCR, ((hs - 1) << 16) | (vs - 1));
    set(BPCR, ((hb - 1) << 16) | (vb - 1));
    set(AWCR, ((ha - 1) << 16) | (va - 1));
    set(TWCR, ((htot - 1) << 16) | (vtot - 1));
    set(BCCR, 0); // background: black, visible if the layer dies

    // Layer 1, exactly the active area. Window positions count from
    // the start of the line/frame, first pixel at the back porch edge.
    set(L1WHPCR, ((ha - 1) << 16) | hb);
    set(L1WVPCR, ((va - 1) << 16) | vb);
    set(L1PFCR, 0b010); // RGB565
    set(L1CACR, 0xFF); // constant alpha: opaque
    set(L1BFCR, (0b100 << 8) | 0b101); // blend by constant alpha only
    set(L1CFBAR, fb as u32);
    // Pitch in bytes << 16, line length = bytes + 3 (RM0399's formula).
    let bytes = t.width * 2;
    set(L1CFBLR, (bytes << 16) | (bytes + 3));
    set(L1CFBLNR, t.height);
    set(L1CR, 1); // layer enable

    set(SRCR, 1); // immediate reload of the shadowed layer registers
    set(GCR, reg(GCR) | GCR_LTDCEN);

    // Panel on. The backlight needs no pin on this board.
    let mut d = gpio::Pin::from_ref(disp).into_output();
    thyra_hal::OutputPin::set_high(&mut d);
    true
}

/// Point the layer at another framebuffer, taking effect at the next
/// vertical blank (SRCR.VBR): tear-free page flipping. The old buffer
/// keeps scanning until then, so do not repaint it before
/// [`flip_pending`] reports the reload consumed; painting the
/// still-scanned buffer is live drawing on glass, which a viewer
/// reports as flicker.
pub fn set_framebuffer(fb: usize) {
    set(L1CFBAR, fb as u32);
    set(SRCR, 2);
}

/// Whether a requested vblank reload is still waiting for its blank.
/// Hardware clears SRCR.VBR when the flip lands; poll this before
/// touching the buffer that was on screen.
pub fn flip_pending() -> bool {
    reg(SRCR) & 2 != 0
}

/// Block until the pending flip lands, calling `park` between polls
/// (pass the scheduler's yield; a driver does not pick scheduling
/// policy). Bounded, so a dead panel cannot wedge the caller.
pub fn wait_flip(mut park: impl FnMut()) {
    for _ in 0..100_000 {
        if !flip_pending() {
            return;
        }
        park();
    }
}

/// The line currently being scanned (CPSR.CYPOS): advancing means the
/// pixel clock is alive and the panel is being driven.
pub fn line_counter() -> u32 {
    reg(CPSR) & 0xFFFF
}

/// Whether the layer FIFO has underrun since the last check (sticky
/// until cleared; left sticky here on purpose, it is a verdict).
pub fn underrun() -> bool {
    reg(ISR) & ISR_FUIF != 0
}
