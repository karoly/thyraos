//! What the chip image puts in `/dev`: the console, the CAAM's
//! entropy source and the two links. The eMMC and the power management
//! chip are the board's, in its own `devices.rs` (`board::devices`).
//! The WiFi module's glue stays here although the module is the
//! board's: it attaches to the platform crate's IP stack, and the
//! board crate cannot depend on the platform. See ADR 0003.

use board_current as board;
use thyra_kernel::dev;
use thyra_kernel::kprintln;

// ---- the console (UART5) ----------------------------------------------------
// U-Boot's own console, inherited configured: the board never programs
// the baud rate, it just keeps using the line the bootloader left.

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "the board's console UART at 115200 8N1, inherited from U-Boot",
    node: Some(board::CONSOLE_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

// ---- the CAAM's true random generator --------------------------------------
// The board's hardware entropy source, brought up once in
// `platform_tasks` so a WiFi association has real randomness to draw a
// nonce from.

/// The CAAM TRNG, the board's hardware entropy source.
pub(crate) static CAAM: thyra_drivers::imx7::caam::CaamRng =
    unsafe { thyra_drivers::imx7::caam::CaamRng::new(board::CAAM.base) };

/// Two draws, because a generator that is running but not regenerating
/// is worse than one that refuses: it looks exactly like it works.
fn rng_status() {
    if !CAAM.init() {
        return kprintln!("  no valid entropy (rtmctl {:#010x})", CAAM.rtmctl());
    }
    let (mut a, mut b) = ([0u8; 16], [0u8; 16]);
    if !CAAM.fill(&mut a) || !CAAM.fill(&mut b) {
        return kprintln!("  a draw did not complete");
    }
    kprintln!("  draw {a:02x?}");
    kprintln!("  draw {b:02x?}");
    kprintln!("  {}", if a == b { "WARNING two draws identical" } else { "producing (draws differ)" });
}

static RNG_DEVICE: dev::Device = dev::Device {
    name: "rng0",
    class: dev::Class::Rng,
    info: "CAAM true random generator (hardware entropy)",
    node: Some(board::CAAM_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(rng_status),
};

// The deterministic generator behind this source is a better thing to
// draw from when it works, being a standardised construction rather
// than raw samples. It does not work here: asked to instantiate through
// a job ring it either refuses or does not finish, and the attempt
// leaves the entropy source unable to produce until it is brought up
// again. So it is not on the path to hardware randomness, and nothing
// calls it. The ring driver itself is sound and submits jobs that
// complete, which is what the engine's other uses will need.

// ---- the two links ----------------------------------------------------------
// The controllers and their pads are this board's; what a link is
// currently doing is the platform's, which owns both of them and is
// what `net` runs on. So the entry is here and the hook points there.

static ETH_DEVICE: dev::Device = dev::Device {
    name: "eth0",
    class: dev::Class::Other("net"),
    info: "FEC gigabit MAC with an AR8035 on its management bus (RJ45)",
    node: Some(board::ENET1_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(thyra_platform::eth_status),
};

static WLAN_DEVICE: dev::Device = dev::Device {
    name: "wlan0",
    class: dev::Class::Other("net"),
    info: "AP6335 module (BCM4339) on uSDHC2, 2.4/5 GHz WPA2",
    node: Some(board::WIFI_SDHC_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(thyra_platform::wlan_status),
};

/// Put the chip image's devices in the registry. Called once from
/// `platform_tasks`, before the board's own.
pub(crate) fn register() {
    for d in [&CONSOLE_DEVICE, &RNG_DEVICE, &ETH_DEVICE, &WLAN_DEVICE] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
