//! The WiFi module: the pads it needs, the power pin, the firmware
//! bytes and the entropy for an association.
//!
//! The board has a socket too, but nothing of it is here. The FEC and
//! the AR8035 beside it are this board's hardware, and everything that
//! drives them (the gates, the management bus, what the link
//! negotiated) is the platform's wired link, which is what `net` runs
//! on. The board's whole part in it is one `/dev` entry pointing
//! there, in `devices.rs`.
//!
//! Split out of this board's `main.rs`. See ADR 0003.

use board_current as board;
use crate::devices::CAAM;

// ---- WiFi (AP6335 module, BCM4339 die, on uSDHC2) -------------------------
// Facts read off this board's vendor device tree and its running Linux
// (2026-08-12): SDIO ID 02d0:4335 behind uSDHC2, WL_REG_ON on
// GPIO4_IO16 (active high), SD2 pads muxed to function 0 with pad
// config 0x19 (CLK) / 0x59 (CMD, DATA0-3), the WiFi control pads at
// mux +0x168/+0x174 in mode 5 (GPIO), and the uSDHC2 clock root at
// 196.36 MHz from SYS_PLL_PFD0/2. U-Boot programs that root itself
// (init_clk_esdhc), so the CCM writes below are normally confirmations.
//
// The board owns exactly this much: the pads, the power pin, the
// firmware bytes and the entropy. Bring-up order, scan, join and the
// data path are the driver's (`bcm43xx::wifi::Wifi`); DHCP, netd and
// the `net`/`ntp`/`http` commands are the platform's, running on the
// module's Ethernet view once it is joined.

static WIFI_HOST: thyra_drivers::imx7::usdhc::Usdhc =
    unsafe { thyra_drivers::imx7::usdhc::Usdhc::new(board::WIFI_SDHC.base) };
static GPIO4: thyra_drivers::imx7::gpio::Gpio =
    unsafe { thyra_drivers::imx7::gpio::Gpio::new(board::GPIO4.base) };

/// WL_REG_ON, the module's power switch.
const WL_REG_ON: u8 = 16;

/// The chip's FullMAC firmware and this module's calibration, lifted
/// off the vendor rootfs (md5-verified; see the port README). Both are
/// downloaded into the chip's RAM at every power-on.
static WIFI_FW: &[u8] = include_bytes!("../../../../bsp/pico-pi-imx7/firmware/fw_bcm4339a0_ag.bin");
static WIFI_NVRAM_TXT: &[u8] = include_bytes!("../../../../bsp/pico-pi-imx7/firmware/nvram_ap6335.txt");

fn wifi_route_pads_and_clocks() {
    let mmio = |off: usize, v: u32| unsafe {
        core::ptr::write_volatile((board::IOMUXC.base + off) as *mut u32, v);
    };
    // SD2 pads to the uSDHC (mux mode 0), pull/drive per the vendor tree.
    for mux in [0x1b8usize, 0x1bc, 0x1c0, 0x1c4, 0x1c8, 0x1cc] {
        mmio(mux, 0);
    }
    mmio(0x428, 0x19); // SD2_CLK
    for pad in [0x42cusize, 0x430, 0x434, 0x438, 0x43c] {
        mmio(pad, 0x59); // SD2_CMD, SD2_DATA0..3
    }
    // WiFi control pads to GPIO (mode 5): WL_REG_ON and the module's
    // host-wake line.
    mmio(0x168, 0x5);
    mmio(0x3d8, 0x59);
    mmio(0x174, 0x5);
    mmio(0x3e4, 0x59);

    unsafe {
        // Gate uSDHC2 on (CCGR109) and make sure its root is running;
        // 0x1100_0001 = enable, SYS_PLL_PFD0 (392.7 MHz), post-div 2.
        core::ptr::write_volatile((board::CCM.base + 0x4000 + 109 * 0x10) as *mut u32, 0x3);
        let root = (board::CCM.base + 0x8000 + 87 * 0x80) as *mut u32;
        if core::ptr::read_volatile(root) & 1 << 28 == 0 {
            core::ptr::write_volatile(root, 0x1100_0001);
        }
    }
}

fn wifi_power(on: bool) {
    GPIO4.dir_output(WL_REG_ON);
    GPIO4.set(WL_REG_ON, on);
}

/// The module as one device. Attached to the platform's IP stack at
/// boot; `net` runs on it after `wifi join`.
pub(crate) static WIFI: thyra_drivers::bcm43xx::wifi::Wifi<thyra_drivers::imx7::usdhc::Usdhc> =
    thyra_drivers::bcm43xx::wifi::Wifi::new(
    &WIFI_HOST,
    wifi_route_pads_and_clocks,
    wifi_power,
    WIFI_FW,
    WIFI_NVRAM_TXT,
);

// Actions only: bring the radio up, look around, join. What it is
// currently doing is `cat /dev/wlan0`, the same question asked the same
// way as for every other device on this board. See ADR 0003.
thyra_cmd::command!(
    "wifi",
    "wifi [scan | join <ssid> <pass>]: bring the radio up, scan, associate",
    |args| {
        let args = args.trim();
        if args.is_empty() {
            return match WIFI.up() {
                Ok(()) => thyra_kernel::kprintln!("wifi: interface up, 'wifi scan' is ready"),
                Err(e) => thyra_kernel::kprintln!("wifi: {e}"),
            };
        }
        if args == "scan" {
            return wifi_scan();
        }
        if let Some(rest) = args.strip_prefix("join ") {
            return wifi_join(rest.trim());
        }
        thyra_kernel::kprintln!("usage: wifi [scan | join <ssid> <pass>]   (state: cat /dev/wlan0)");
    }
);

/// Broadcast scan: print hits as their events land.
fn wifi_scan() {
    let r = WIFI.scan(|hit| {
        let ssid = core::str::from_utf8(&hit.ssid[..hit.ssid_len]).unwrap_or("<binary>");
        thyra_kernel::kprintln!(
            "  {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}  {}",
            hit.bssid[0], hit.bssid[1], hit.bssid[2],
            hit.bssid[3], hit.bssid[4], hit.bssid[5],
            if ssid.is_empty() { "<hidden>" } else { ssid },
        );
    });
    match r {
        Ok(n) => thyra_kernel::kprintln!("wifi: scan complete, {n} networks"),
        Err(e) => thyra_kernel::kprintln!("wifi: {e}"),
    }
}

/// Join a WPA2-PSK network: `wifi join <ssid> <passphrase>`. The SSID
/// may not contain spaces here (the passphrase is everything after the
/// first space). Once keyed, the platform brings IP up on the link.
fn wifi_join(rest: &str) {
    let Some((ssid, psk)) = rest.split_once(' ') else {
        return thyra_kernel::kprintln!("usage: wifi join <ssid> <passphrase>");
    };
    let psk = psk.trim();
    if psk.len() < 8 || psk.len() > 63 {
        return thyra_kernel::kprintln!("wifi: passphrase must be 8..63 characters");
    }
    // Passphrase + SSID to the PMK, on the host (the chip can't).
    let pmk = thyra_wpa::pmk(psk.as_bytes(), ssid.as_bytes());
    let snonce = wifi_snonce();
    match WIFI.join(ssid, pmk, snonce) {
        Ok(_) => thyra_kernel::kprintln!("wifi: link UP (4-way handshake complete, keys installed)"),
        Err(e) => return thyra_kernel::kprintln!("wifi: {e}"),
    }
    // Over the radio, explicitly. This board also has a socket, and
    // asking for whichever link is ready would hand a joined station
    // the cable instead.
    if let Err(e) = thyra_platform::net_up_wifi() {
        thyra_kernel::kprintln!("wifi: {e}");
    }
}

/// A 32-byte SNonce for one association. Prefers the CAAM hardware
/// TRNG; if it faults, falls back to a timer-jitter hash (unique per
/// association, which is what the 4-way handshake needs).
fn wifi_snonce() -> [u8; 32] {
    let mut out = [0u8; 32];
    if CAAM.fill(&mut out) {
        return out;
    }
    thyra_kernel::kprintln!("wifi: CAAM TRNG unavailable, using timer entropy");
    wifi_snonce_fallback()
}

fn wifi_snonce_fallback() -> [u8; 32] {
    use core::sync::atomic::{AtomicU32, Ordering};
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let mut seed = [0u8; 64];
    let mut n = 0;
    for _ in 0..8 {
        let t = thyra_kernel::timer::ticks();
        seed[n..n + 4].copy_from_slice(&t.to_le_bytes());
        n += 4;
        // A brief, variable spin so successive samples differ.
        for _ in 0..(t & 0x3ff) {
            core::hint::spin_loop();
        }
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    seed[n..n + 4].copy_from_slice(&seq.to_le_bytes());
    n += 4;
    // Expand to 32 bytes via two SHA-1s.
    let mut out = [0u8; 32];
    let h1 = thyra_wpa::sha1::sha1(&seed[..n]);
    out[..20].copy_from_slice(&h1);
    seed[n] = 1;
    let h2 = thyra_wpa::sha1::sha1(&seed[..n + 1]);
    out[20..32].copy_from_slice(&h2[..12]);
    out
}

