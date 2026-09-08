//! What this board puts in `/dev`.
//!
//! Every driver the board grows registers here so `ls /dev` has one
//! source and `cat /dev/<name>` reads it (ADR 0003).

use thyra_drivers::mcxn::syscon;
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

/// `cat /dev/clk`: the tree as the selectors say it.
fn clk_status() {
    kprintln!(
        "  main: SCG SCS {} AHBCLKDIV {} -> {} MHz decoded, RWSC {}",
        syscon::main_select(),
        syscon::ahb_div(),
        syscon::cpu_hz().unwrap_or(0) / 1_000_000,
        syscon::flash_wait_states_now()
    );
    kprintln!("  fro_hf: {} MHz by its range bit", syscon::fro_hf_hz() / 1_000_000);
}

static CLK_DEVICE: dev::Device = dev::Device {
    name: "clk",
    class: dev::Class::Other("clock"),
    info: "clock tree: the SCG's main clock select, the AHB divider and FRO_HF's range",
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
