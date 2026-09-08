//! What this board puts in `/dev`.
//!
//! Every driver the board grows registers here so `ls /dev` has one
//! source and `cat /dev/<name>` reads it (ADR 0003).

use board_current as board;
use thyra_drivers::lpc55::{freqme, syscon};
use thyra_kernel::dev;
use thyra_kernel::kprintln;

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "Flexcomm 0 USART on P0.30/P0.29 via the LPC-Link2 VCP, 115200 8N1",
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

/// `cat /dev/clk`: the tree as the selectors say it, and the main
/// clock and the FROs as the frequency meter measures them against
/// the crystal.
fn clk_status() {
    let t = syscon::ClockTree::read(board::XTAL_HZ);
    kprintln!(
        "  main: MAINCLKSELA {} MAINCLKSELB {} AHBCLKDIV {} -> {} MHz decoded, FLASHTIM {}",
        t.sel_a,
        t.sel_b,
        t.ahb_div,
        t.cpu_hz().unwrap_or(0) / 1_000_000,
        t.flashtim
    );
    kprintln!(
        "  pll0: source {} N {} M {} P {} {}{}",
        t.pll0_sel,
        t.pll0_n,
        t.pll0_m,
        t.pll0_p,
        if t.pll0_powered { "powered" } else { "off" },
        if t.pll0_locked { ", locked" } else { "" }
    );
    if !t.crystal_ready {
        return kprintln!("  crystal: not ready, nothing to measure against");
    }
    let mhz = |hz: u32| (hz / 1_000_000, (hz % 1_000_000) / 1_000);
    for (name, src) in [
        ("main", freqme::Source::Main),
        ("fro_hf", freqme::Source::Fro96M),
        ("fro_12m", freqme::Source::Fro12M),
        ("fro_1m", freqme::Source::Fro1M),
        ("osc_32k", freqme::Source::Osc32K),
    ] {
        match freqme::measure(src, freqme::Source::Crystal, board::XTAL_HZ, 16) {
            Some(hz) => {
                let (m, k) = mhz(hz);
                kprintln!("  {name}: {m}.{k:03} MHz against the {} MHz crystal", board::XTAL_HZ / 1_000_000)
            }
            None => kprintln!("  {name}: no count (not running?)"),
        }
    }
}

static CLK_DEVICE: dev::Device = dev::Device {
    name: "clk",
    class: dev::Class::Other("clock"),
    info: "clock tree: SYSCON selectors, PLL0, and the frequency meter against the 16 MHz crystal",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(clk_status),
};

/// Put this board's devices in the registry. Called once from
/// `platform_tasks`, in every image.
pub(crate) fn register() {
    for d in [&CONSOLE_DEVICE, &CLK_DEVICE] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
