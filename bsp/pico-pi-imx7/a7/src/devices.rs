//! What this board puts in `/dev`.
//!
//! One file for everything the board publishes, so `ls /dev` has a
//! single source and each entry's live state is one hook away. The
//! hardware itself lives in the module that owns it; this is the shelf
//! it is put on. See ADR 0003.
//!
//! Split out of this board's `main.rs`, which had grown to 1250 lines.

use board_current as board;
use thyra_kernel::dev;
use thyra_kernel::kprintln;

// ---- the console (UART5) ----------------------------------------------------
// U-Boot's own console, inherited configured: the board never programs
// the baud rate, it just keeps using the line the bootloader left.

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "UART5 at 115200 8N1, inherited from U-Boot",
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

// ---- the on-module eMMC (uSDHC3) -------------------------------------------
// This board's only storage: there is no microSD slot on the baseboard
// (uSDHC1 is wired for one that is not populated). U-Boot boots from
// this eMMC, so its pads and clock are already live when it hands us
// the image; identification is all that is left.
//
// It also carries the vendor Linux, an 8 MB FAT boot partition and a
// 3.6 GB rootfs, so it is registered READ-ONLY: the handle refuses
// every write with Nack, which the shell reports as "device is
// read-only", and `mkfs emmc0` cannot destroy that install. Mounting
// lands on the FAT boot partition, so `ls /mnt/emmc0` shows what U-Boot
// loads.

type EmmcDev = thyra_drivers::sd::Emmc<thyra_drivers::imx7::usdhc::Usdhc>;
type EmmcErr = thyra_drivers::sd::CardError<thyra_drivers::imx7::usdhc::SdError>;

fn emmc_up() -> Result<EmmcDev, EmmcErr> {
    // SAFETY: the board tree owns this MMIO base.
    let host = unsafe { thyra_drivers::imx7::usdhc::Usdhc::new(board::EMMC_SDHC.base) };
    thyra_drivers::sd::Emmc::identify(host)
}

static EMMC: dev::LazyBlock<EmmcDev, EmmcErr> = dev::LazyBlock::new(emmc_up);

/// Capacity, which is the one thing about this device that is not
/// knowable until it has answered: a card that never identified
/// reports zero, and that is the useful reading.
fn emmc_status() {
    match dev::Block::blocks(&EMMC) {
        0 => kprintln!("  did not identify (no answer on uSDHC3)"),
        n => kprintln!("  {} MiB, {n} sectors, read-only", n / 2048),
    }
}

static EMMC_DEVICE: dev::Device = dev::Device {
    name: "emmc0",
    class: dev::Class::Block,
    info: "on-module eMMC on uSDHC3 (U-Boot lives in the first 4 MiB)",
    block: Some(&EMMC),
    flash: None,
    // U-Boot's image sits at LBA 2 and the vendor layout keeps
    // everything below LBA 8192 for it. A format starts after that, or
    // the board stops booting.
    reserved: 8192,
    status: Some(emmc_status),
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
    block: None,
    flash: None,
    reserved: 0,
    status: Some(thyra_platform::eth_status),
};

static WLAN_DEVICE: dev::Device = dev::Device {
    name: "wlan0",
    class: dev::Class::Other("net"),
    info: "AP6335 module (BCM4339) on uSDHC2, 2.4/5 GHz WPA2",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(thyra_platform::wlan_status),
};

// ---- the power management chip ---------------------------------------------

static PMIC_DEVICE: dev::Device = dev::Device {
    name: "pmic0",
    class: dev::Class::Other("pmic"),
    info: "PFUZE3000 at 0x08 on I2C4 (SW1A is VDD_ARM, SW1B is VDD_SOC)",
    block: None,
    flash: None,
    reserved: 0,
    status: Some(crate::power::pmic_status),
};

/// Put this board's devices in the registry. Called once from
/// `platform_tasks`, in every image.
pub(crate) fn register() {
    for d in [
        &CONSOLE_DEVICE,
        &EMMC_DEVICE,
        &RNG_DEVICE,
        &ETH_DEVICE,
        &WLAN_DEVICE,
        &PMIC_DEVICE,
    ] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
