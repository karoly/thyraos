//! ThyraOS on the TechNexion Pico-Pi i.MX7D: Cortex-A7 (32-bit ARMv7-A).
//!
//! Chainloaded by U-Boot: `loady 0x80800000` then `go`. The bootloader
//! leaves UART5 configured (it is its own console), so we inherit a
//! working serial line and take over the vector table and timer.
//!
//! Run: `cargo xtask run pico` builds the image and streams it over the
//! console via Y-modem, the same path as the Duo S.

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::imx7::uart::ImxUart;
use thyra_hal::{SerialRx, SerialTx};
use thyra_kernel::BootInfo;

static mut UART: ImxUart = unsafe { ImxUart::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    // SAFETY: the kernel console serialises writers; the driver is
    // stateless MMIO.
    unsafe { (*core::ptr::addr_of_mut!(UART)).write_byte(b) }
}

static INPUT_PUMP: thyra_kernel::task::Task<8192> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        // SAFETY: only reader of the RX side.
        while let Some(b) = unsafe { (*core::ptr::addr_of_mut!(UART)).read_byte() } {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep(2);
    }
}

fn platform_tasks() {
    // DDR survives our reset, and so does a previously started M4: it
    // would keep pushing into a ring whose indices this boot knows
    // nothing about, and the pump would forward stale DDR forever (a
    // console flood, seen on silicon). The A7 owns the M4's lifecycle,
    // so a fresh A7 means a held M4 and a fresh ring; `core start`
    // brings it up matched with THIS image. Same lesson as the DISCO's
    // shared-SRAM flag zeroing.
    m4_stop();
    M4_RING.reset(thyra_arch_armv7a::dcache_clean);

    // Configure the CAAM TRNG once so entropy is ready when WiFi needs
    // an SNonce (and for the `caam` command).
    if !CAAM.init() {
        thyra_kernel::kprintln!("caam: TRNG did not validate at boot (SNonce will use fallback)");
    }

    // The IP stack runs on the WiFi module once it is joined.
    thyra_platform::attach_wifi(&WIFI);

    INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
    M4_PUMP.spawn("m4-pump", 3, m4_pump).unwrap();

    // The eMMC, so `ls /dev`, `mount emmc0` and the file commands have
    // something to work with on this board (read-only: it is the
    // vendor Linux's disk).
    thyra_kernel::dev::register(&EMMC_DEVICE);
}

thyra_cmd::command!("caam", "caam: read hardware entropy from the CAAM TRNG", |_| {
    // Re-run the entropy-delay search in case it did not validate at
    // boot, then draw twice and confirm the draws differ.
    let ok = CAAM.init();
    thyra_kernel::kprintln!(
        "caam: init {ok}, rtmctl {:#010x} rdsta {:#010x}",
        CAAM.rtmctl(),
        CAAM.rdsta()
    );
    let mut a = [0u8; 16];
    let mut b = [0u8; 16];
    let oka = CAAM.fill(&mut a);
    let okb = CAAM.fill(&mut b);
    if oka && okb {
        thyra_kernel::kprintln!("caam: draw1 {:02x?}", a);
        thyra_kernel::kprintln!("caam: draw2 {:02x?}", b);
        if a == b {
            thyra_kernel::kprintln!("caam: WARNING two draws identical");
        } else {
            thyra_kernel::kprintln!("caam: OK (hardware entropy, draws differ)");
        }
    } else {
        thyra_kernel::kprintln!("caam: TRNG read failed (oka {oka} okb {okb})");
    }
});

// ---- Cortex-M4 lifecycle ---------------------------------------------------
// The M4 kernel image rides inside this one; `m4 start` copies it to
// DDR, plants SP/PC at the M4 boot location and releases the core via
// the SRC. Facts from U-Boot's imx_bootaux.c and imx7 imx-regs.h:
// boot words at OCRAM_S 0x0018_0000, SRC_M4RCR at 0x3039_000C with
// SW_M4C_NON_SCLR_RST = bit 0 (hold in reset) and ENABLE_M4 = bit 3.

static M4_IMAGE: &[u8] = include_bytes!(env!("THYRA_M4_IMAGE"));

const OCRAM_S: usize = 0x0018_0000;
const SRC_M4RCR: usize = 0x3039_000C;
const M4_HOLD_RESET: u32 = 1 << 0;
const M4_ENABLE: u32 = 1 << 3;

static M4_RING: thyra_drivers::ncring::NcRing =
    unsafe { thyra_drivers::ncring::NcRing::at(board::M4_LOG_RING_ADDR) };

fn m4_running() -> bool {
    let rcr = unsafe { core::ptr::read_volatile(SRC_M4RCR as *const u32) };
    rcr & M4_ENABLE != 0 && rcr & M4_HOLD_RESET == 0
}

fn m4_start() {
    use thyra_arch_armv7a::{dcache_clean, dcache_invalidate};
    // Ring first: the M4's boot gate is the ring magic.
    M4_RING.reset(dcache_clean);
    // Image into its DDR home, written back so the M4 (uncached) sees it.
    unsafe {
        core::ptr::copy_nonoverlapping(
            M4_IMAGE.as_ptr(),
            board::M4_IMAGE_ADDR as *mut u8,
            M4_IMAGE.len(),
        );
    }
    dcache_clean(board::M4_IMAGE_ADDR, M4_IMAGE.len());
    // Boot words: SP and PC from the image's vector table.
    unsafe {
        let sp = core::ptr::read_volatile(board::M4_IMAGE_ADDR as *const u32);
        let pc = core::ptr::read_volatile((board::M4_IMAGE_ADDR + 4) as *const u32);
        core::ptr::write_volatile(OCRAM_S as *mut u32, sp);
        core::ptr::write_volatile((OCRAM_S + 4) as *mut u32, pc);
    }
    dcache_clean(OCRAM_S, 8);
    dcache_invalidate(board::M4_LOG_RING_ADDR, thyra_drivers::ncring::RING_SIZE);
    unsafe {
        let rcr = core::ptr::read_volatile(SRC_M4RCR as *const u32);
        core::ptr::write_volatile(
            SRC_M4RCR as *mut u32,
            (rcr & !M4_HOLD_RESET) | M4_ENABLE,
        );
    }
}

fn m4_stop() {
    unsafe {
        let rcr = core::ptr::read_volatile(SRC_M4RCR as *const u32);
        core::ptr::write_volatile(SRC_M4RCR as *mut u32, rcr | M4_HOLD_RESET);
    }
}

// Same command vocabulary as every AMP board (`core start|stop|
// restart`): the DISCO drives its M4 through a shared-SRAM boot gate,
// this board drives its M4 through the SRC. One UX, per-board
// mechanism.
thyra_cmd::command!("core", "core [start|stop|restart]: peer core lifecycle", |args| {
    match args.trim() {
        "" => thyra_kernel::kprintln!(
            "M4 {} (image {} bytes)",
            if m4_running() { "running" } else { "held in reset" },
            M4_IMAGE.len()
        ),
        "start" => {
            if m4_running() {
                return thyra_kernel::kprintln!("M4 already running (`core restart`?)");
            }
            m4_start();
            thyra_kernel::kprintln!("M4 released (console follows via the log ring)");
        }
        "stop" => {
            m4_stop();
            thyra_kernel::kprintln!("M4 held in reset");
        }
        "restart" => {
            m4_stop();
            thyra_kernel::sched::sleep_ms(10);
            m4_start();
            thyra_kernel::kprintln!("M4 restarted");
        }
        _ => thyra_kernel::kprintln!("usage: core [start|stop|restart]"),
    }
});

/// Forward the M4's console ring to the real UART, line-buffered, with
/// the cache maintenance the non-coherent link needs.
static M4_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn m4_pump() {
    use thyra_arch_armv7a::{dcache_clean, dcache_invalidate};
    let mut buf = [0u8; 256];
    let mut line = [0u8; 160];
    let mut n = 0;
    loop {
        let got = M4_RING.drain(dcache_invalidate, dcache_clean, &mut buf);
        for &b in &buf[..got] {
            line[n] = b;
            n += 1;
            if b == b'\n' || n == line.len() {
                thyra_kernel::kprint!("m4: ");
                thyra_kernel::console::emit_raw(&line[..n]);
                n = 0;
            }
        }
        thyra_kernel::sched::sleep(2);
    }
}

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

static EMMC: thyra_kernel::dev::LazyBlock<EmmcDev, EmmcErr> =
    thyra_kernel::dev::LazyBlock::new(emmc_up);

static EMMC_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
    name: "emmc0",
    class: thyra_kernel::dev::Class::Block,
    info: "on-module eMMC on uSDHC3 (U-Boot lives in the first 4 MiB)",
    block: Some(&EMMC),
    flash: None,
    // U-Boot's image sits at LBA 2 and the vendor layout keeps
    // everything below LBA 8192 for it. A format starts after that, or
    // the board stops booting.
    reserved: 8192,
};

static WIFI_HOST: thyra_drivers::imx7::usdhc::Usdhc =
    unsafe { thyra_drivers::imx7::usdhc::Usdhc::new(board::WIFI_SDHC.base) };
static GPIO4: thyra_drivers::imx7::gpio::Gpio =
    unsafe { thyra_drivers::imx7::gpio::Gpio::new(board::GPIO4.base) };

/// WL_REG_ON, the module's power switch.
const WL_REG_ON: u8 = 16;

/// The chip's FullMAC firmware and this module's calibration, lifted
/// off the vendor rootfs (md5-verified; see the port README). Both are
/// downloaded into the chip's RAM at every power-on.
static WIFI_FW: &[u8] = include_bytes!("../../firmware/fw_bcm4339a0_ag.bin");
static WIFI_NVRAM_TXT: &[u8] = include_bytes!("../../firmware/nvram_ap6335.txt");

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
static WIFI: thyra_drivers::bcm43xx::wifi::Wifi<thyra_drivers::imx7::usdhc::Usdhc> =
    thyra_drivers::bcm43xx::wifi::Wifi::new(
    &WIFI_HOST,
    wifi_route_pads_and_clocks,
    wifi_power,
    WIFI_FW,
    WIFI_NVRAM_TXT,
);

thyra_cmd::command!(
    "wifi",
    "wifi [scan | join <ssid> <pass> | status]: BCM4339 WiFi",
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
        if args == "status" {
            let s = WIFI.status();
            return thyra_kernel::kprintln!(
                "wifi: {}{}",
                match (s.up, s.joined) {
                    (false, _) => "down (run 'wifi')",
                    (true, false) => "up, not joined (run 'wifi join <ssid> <pass>')",
                    (true, true) => "joined; `net` shows the address",
                },
                if s.joined {
                    let m = s.mac;
                    thyra_kernel::kprintln!(
                        "wifi: mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                        m[0], m[1], m[2], m[3], m[4], m[5]
                    );
                    ""
                } else {
                    ""
                }
            );
        }
        thyra_kernel::kprintln!("usage: wifi [scan | join <ssid> <pass> | status]");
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
    if let Err(e) = thyra_platform::net_up() {
        thyra_kernel::kprintln!("wifi: {e}");
    }
}

/// The CAAM TRNG, the board's hardware entropy source.
static CAAM: thyra_drivers::imx7::caam::CaamRng =
    unsafe { thyra_drivers::imx7::caam::CaamRng::new(board::CAAM.base) };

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

fn irq_init() {
    thyra_arch_armv7a::init_irqs_and_timer(board::GICD.base, board::GICC.base);
}

/// Reset the SoC. The i.MX7 has no architectural reset, so drive WDOG1's
/// software-reset path: clearing `WCR.SRS` (bit 4) asserts the system
/// reset immediately. `WCR` is a 16-bit register; a 32-bit write does
/// not take. This lands back in U-Boot, which will autoboot Linux; use
/// `cargo xtask run pico` to get ThyraOS back.
fn reboot() -> ! {
    const WCR: usize = 0x00; // watchdog control register
    const WCR_WDE: u16 = 1 << 2; // watchdog enable
    unsafe {
        core::ptr::write_volatile((board::WDOG1.base + WCR) as *mut u16, WCR_WDE);
    }
    thyra_arch_armv7a::park()
}

fn no_notify() {}


fn no_irq_register(_irq: usize, _handler: fn()) {}

#[cfg(feature = "board-app")]
use thyra_board_pico::spawn_all;
#[cfg(all(feature = "examples", not(feature = "board-app")))]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "examples", feature = "board-app")))]
compile_error!("build through `cargo xtask`");

#[no_mangle]
extern "C" fn kmain(dtb: usize) -> ! {
    // U-Boot hands off with the D-cache DISABLED (SCTLR.C clear; every
    // memory access measured 805 cycles flat, cached now 166): turning
    // I+D on under the inherited tables is a 4.2x context switch and
    // 4.3x throughput win, measured by the suite.
    thyra_arch_armv7a::enable_caches();
    thyra_arch_armv7a::init_cpu();
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "armv7a",
        platform: "pico-pi-imx7",
        // U-Boot's `go` passes no tree (boot.s sends 0); the board's
        // own compiled tree fills in so /dt is never empty.
        dtb: if dtb != 0 { dtb } else { board::DTB.as_ptr() as usize },
        irq_init,
        sync_code: thyra_arch_armv7a::sync_code,
        idle: thyra_arch_armv7a::wait_for_interrupt,
        park: thyra_arch_armv7a::park,
        reboot,
        preemptive: true,
        measure_cpu_hz: thyra_arch_armv7a::measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: 0,
        irq_register: thyra_arch_armv7a::irq_register,
        ipc_notify: no_notify,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv7a::SCHED_API,
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_armv7a::park()
}
