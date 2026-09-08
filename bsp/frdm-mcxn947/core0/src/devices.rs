//! What this board puts in `/dev`.
//!
//! Every driver the board grows registers here so `ls /dev` has one
//! source and `cat /dev/<name>` reads it (ADR 0003).

use board_current as board;
use thyra_drivers::mcxn::{freqme, syscon};
use thyra_kernel::dev;
use thyra_kernel::kprintln;

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "LP_FLEXCOMM 4 LPUART on P1.8/P1.9 via the MCU-Link VCP, 115200 8N1",
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

/// `cat /dev/clk`: the tree as the selectors say it, the regulators,
/// and the clocks as the frequency meter measures them against the
/// crystal.
fn clk_status() {
    let t = syscon::ClockTree::read();
    kprintln!(
        "  main: SCG SCS {} AHBCLKDIV {} -> {} MHz decoded, RWSC {}",
        t.scs,
        t.ahb_div,
        t.cpu_hz().unwrap_or(0) / 1_000_000,
        t.rwsc
    );
    kprintln!(
        "  pll0: {}{}, {} MHz from its dividers; fro_hf {} MHz by its range bit",
        if t.pll0_powered { "powered" } else { "off" },
        if t.pll0_locked { ", locked" } else { "" },
        t.pll0_hz.unwrap_or(0) / 1_000_000,
        t.fro_hf_hz / 1_000_000
    );
    kprintln!(
        "  spc: core LDO level {}, DC-DC level {}, SRAM VSM {} (1 mid drive 1.0 V, 2 over drive 1.2 V)",
        t.coreldo_lvl,
        t.dcdc_lvl,
        t.sram_vsm
    );
    if !t.crystal_ready {
        return kprintln!("  crystal: not ready, nothing to measure against");
    }
    for (name, src) in [
        ("cpu", freqme::Source::CpuAhb),
        ("fro_hf", freqme::Source::FroHf),
        ("fro_12m", freqme::Source::Fro12M),
        ("osc_32k", freqme::Source::Osc32K),
    ] {
        match freqme::measure(src, freqme::Source::Crystal, board::XTAL_HZ, 16) {
            Some(hz) => kprintln!(
                "  {name}: {}.{:03} MHz against the {} MHz crystal",
                hz / 1_000_000,
                (hz % 1_000_000) / 1_000,
                board::XTAL_HZ / 1_000_000
            ),
            None => kprintln!("  {name}: no count (not running?)"),
        }
    }
}

static CLK_DEVICE: dev::Device = dev::Device {
    name: "clk",
    class: dev::Class::Other("clock"),
    info: "clock tree: the SCG's selectors, PLL0, the SPC's regulator levels, and the frequency meter against the 24 MHz crystal",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(clk_status),
};

pub fn register() {
    for d in [&CONSOLE_DEVICE, &CLK_DEVICE] {
        if !dev::register(d) {
            kprintln!("dev: no slot for {}", d.name);
        }
    }
}
