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

    INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
    M4_PUMP.spawn("m4-pump", 3, m4_pump).unwrap();
}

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
thyra_kernel::command!("core", "core [start|stop|restart]: peer core lifecycle", |args| {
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

// ---- WiFi bring-up (AP6335 module, BCM4339 die, on uSDHC2) -----------------
// Facts read off this board's vendor device tree and its running Linux
// (2026-08-12): SDIO ID 02d0:4335 behind uSDHC2, WL_REG_ON on
// GPIO4_IO16 (active high), SD2 pads muxed to function 0 with pad
// config 0x19 (CLK) / 0x59 (CMD, DATA0-3), the WiFi control pads at
// mux +0x168/+0x174 in mode 5 (GPIO), and the uSDHC2 clock root at
// 196.36 MHz from SYS_PLL_PFD0/2. U-Boot programs that root itself
// (init_clk_esdhc), so the CCM writes below are normally confirmations.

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

/// Scratch for the download (CMD53 staging), the processed NVRAM blob
/// and a frame/console buffer. Statics, not shell stack.
static mut WIFI_BUFS: ([u8; 512], [u8; 4096], [u8; 4096]) = ([0; 512], [0; 4096], [0; 4096]);

/// The live WLAN control handle once `wifi` has brought the chip up.
static mut WLAN: Option<thyra_drivers::bcm43xx::wlan::Wlan<'static>> = None;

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

thyra_kernel::command!("wifi", "wifi [scan]: BCM4339 bring-up, then scanning", |args| {
    use thyra_drivers::imx7::usdhc;
    match args.trim() {
        "" => {}
        "scan" => return wifi_scan(),
        _ => return thyra_kernel::kprintln!("usage: wifi [scan]"),
    }
    if unsafe { (*core::ptr::addr_of!(WLAN)).is_some() } {
        return thyra_kernel::kprintln!("wifi: already up (try 'wifi scan')");
    }
    wifi_route_pads_and_clocks();
    // Power cycle the module: REG_ON low, then high, then let the
    // chip's internal power-up finish (the datasheet asks for ms, the
    // vendor driver waits far longer; be generous, this is bring-up).
    GPIO4.dir_output(WL_REG_ON);
    GPIO4.set(WL_REG_ON, false);
    thyra_kernel::sched::sleep_ms(10);
    GPIO4.set(WL_REG_ON, true);
    thyra_kernel::sched::sleep_ms(150);

    if let Err(e) = WIFI_HOST.init() {
        return thyra_kernel::kprintln!("wifi: host init failed: {e:?}");
    }
    let card = match usdhc::enumerate(&WIFI_HOST) {
        Ok(card) => {
            thyra_kernel::kprintln!(
                "wifi: SDIO card up: {:04x}:{:04x} (ocr {:#010x}, {} functions, rca {:#06x}, cccr rev {:#04x})",
                card.vendor,
                card.device,
                card.ocr,
                card.functions,
                card.rca,
                card.cccr_rev,
            );
            card
        }
        Err(e) => return thyra_kernel::kprintln!("wifi: enumeration failed: {e:?}"),
    };
    let _ = card;

    // Slice 2: through function 1 onto the chip's backplane.
    let bp = thyra_drivers::bcm43xx::Backplane::new(&WIFI_HOST);
    if let Err(e) = bp.full_speed() {
        return thyra_kernel::kprintln!("wifi: full-speed switch failed: {e:?}");
    }
    if let Err(e) = bp.enable_f1() {
        return thyra_kernel::kprintln!("wifi: F1 enable failed: {e:?}");
    }
    if let Err(e) = bp.request_alp() {
        return thyra_kernel::kprintln!("wifi: ALP clock not granted: {e:?}");
    }
    if let Err(e) = bp.set_block_size(1, 64) {
        return thyra_kernel::kprintln!("wifi: F1 block size failed: {e:?}");
    }
    match bp.chip_id() {
        Ok((id, rev)) => {
            thyra_kernel::kprintln!("wifi: backplane up: chip {id:#06x} rev {rev}")
        }
        Err(e) => return thyra_kernel::kprintln!("wifi: backplane read failed: {e:?}"),
    }

    // Slice 3: firmware and NVRAM into chip RAM, then let it boot.
    let cores = match bp.discover_cores() {
        Ok(c) => c,
        Err(e) => return thyra_kernel::kprintln!("wifi: EROM walk failed: {e:?}"),
    };
    thyra_kernel::kprintln!(
        "wifi: cores: cc {:#010x} sdiod {:#010x} arm {:#010x}/{:#010x} d11 {:#010x}",
        cores.chipcommon,
        cores.sdiod,
        cores.arm,
        cores.arm_wrap,
        cores.d11,
    );
    if bp.request_ht().is_err() {
        // Not fatal: the download also runs on the ALP clock, just
        // slower; report and continue.
        thyra_kernel::kprintln!("wifi: HT clock not granted, downloading on ALP");
    }
    // SAFETY: the shell runs commands one at a time; these buffers
    // belong to this command alone.
    let (scratch, nvbuf, console) = unsafe { &mut *core::ptr::addr_of_mut!(WIFI_BUFS) };
    let nvlen = thyra_drivers::bcm43xx::build_nvram(WIFI_NVRAM_TXT, nvbuf);
    thyra_kernel::kprintln!(
        "wifi: downloading {} bytes firmware + {} bytes nvram",
        WIFI_FW.len(),
        nvlen
    );
    if let Err(e) = bp.start_firmware(&cores, WIFI_FW, &nvbuf[..nvlen], scratch) {
        return thyra_kernel::kprintln!("wifi: firmware start failed: {e:?}");
    }
    // Give the CR4 time to boot and publish its shared area.
    thyra_kernel::sched::sleep_ms(250);
    let caddr = match bp.console_addr() {
        Ok(a) => a,
        Err(e) => return thyra_kernel::kprintln!("wifi: no shared area from firmware: {e:?}"),
    };
    match bp.read_console(caddr, console) {
        Ok(n) => {
            for line in console[..n].split(|&b| b == b'\n') {
                if line.is_empty() {
                    continue;
                }
                if let Ok(s) = core::str::from_utf8(line) {
                    thyra_kernel::kprintln!("wl: {}", s.trim_end());
                }
            }
            thyra_kernel::kprintln!("wifi: firmware is up ({n} console bytes)");
        }
        Err(e) => return thyra_kernel::kprintln!("wifi: console read failed: {e:?}"),
    }

    // Slice 4: open function 2 and speak BCDC to the firmware.
    use thyra_drivers::bcm43xx::wlan::{Wlan, WLC_UP};
    let mut wl = Wlan::new(bp, &cores);
    if let Err(e) = wl.f2_up() {
        return thyra_kernel::kprintln!("wifi: F2 bring-up failed: {e:?}");
    }
    let frames = console; // console dump is done; reuse as frame buffer
    // Subscribe to the events the scan and join paths read. GET the
    // firmware's mask (its length is the firmware's truth: 16 bytes is
    // BUFTOOSHORT for this one), OR our bits in, SET the same length.
    let mut mask = [0u8; 64];
    let mask_len = match wl.iovar_get("event_msgs", 64, frames, |_| {}) {
        Ok(n) if n > 0 && n <= 64 => {
            mask[..n].copy_from_slice(&frames[..n]);
            n
        }
        _ => 24,
    };
    for bit in [0u32, 3, 7, 11, 16, 46, 69] {
        mask[(bit / 8) as usize] |= 1 << (bit % 8);
    }
    if let Err(e) = wl.iovar_set("event_msgs", &mask[..mask_len], frames, |_| {}) {
        thyra_kernel::kprintln!("wifi: event mask set failed: {e:?}");
        let mut head = [0u8; 16];
        let (ints, seq, max) = wl.debug_snapshot(&mut head);
        thyra_kernel::kprintln!(
            "wifi: intstatus {ints:#010x} tx_seq {seq} tx_max {max} f2 head {:02x?}",
            head
        );
        return wifi_dump_fw_console(wl.backplane());
    }
    // The firmware's minimum-power-consumption logic downs the WLAN
    // core whenever it is idle and unassociated, which also blocks
    // active scanning; hold it up while we are the ones driving.
    if let Err(e) = wl.iovar_set("mpc", &0u32.to_le_bytes(), frames, |_| {}) {
        thyra_kernel::kprintln!("wifi: mpc=0 failed: {e:?} (continuing)");
    }
    if let Err(e) = wl.ioctl(true, WLC_UP, &[], frames, |_| {}) {
        thyra_kernel::kprintln!("wifi: WLC_UP failed: {e:?}");
        return wifi_dump_fw_console(wl.backplane());
    }
    // SAFETY: shell commands run one at a time; WLAN is only touched here.
    unsafe { *core::ptr::addr_of_mut!(WLAN) = Some(wl) };
    thyra_kernel::kprintln!("wifi: interface up, 'wifi scan' is ready");
});

/// Diagnostic: dump whatever the firmware wrote to its in-RAM console
/// since boot (it logs protocol complaints there).
fn wifi_dump_fw_console(bp: &thyra_drivers::bcm43xx::Backplane) {
    // SAFETY: single-threaded shell.
    let (_, _, console) = unsafe { &mut *core::ptr::addr_of_mut!(WIFI_BUFS) };
    let Ok(addr) = bp.console_addr() else { return };
    let Ok(n) = bp.read_console(addr, console) else { return };
    for line in console[..n].split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        if let Ok(s) = core::str::from_utf8(line) {
            thyra_kernel::kprintln!("wl: {}", s.trim_end());
        }
    }
}

/// Broadcast scan: fire an escan and print hits as their events land.
fn wifi_scan() {
    use thyra_drivers::bcm43xx::wlan::{escan_request, parse_escan_hit, Event, CH_EVENT, E_ESCAN_RESULT};
    // SAFETY: single-threaded shell, as above.
    let wl = match unsafe { (*core::ptr::addr_of_mut!(WLAN)).as_mut() } {
        Some(wl) => wl,
        None => return thyra_kernel::kprintln!("wifi: not up yet, run 'wifi' first"),
    };
    let (_, _, frames) = unsafe { &mut *core::ptr::addr_of_mut!(WIFI_BUFS) };

    let mut req = [0u8; 80];
    let n = escan_request(0x53ca, &mut req);
    if let Err(e) = wl.iovar_set("escan", &req[..n], frames, |_| {}) {
        return thyra_kernel::kprintln!("wifi: escan start failed: {e:?}");
    }
    let deadline = thyra_kernel::timer::ticks().wrapping_add(1500); // 15 s
    let mut hits = 0u32;
    // Remember BSSIDs already printed: the firmware sends one partial
    // per beacon, so a nearby AP appears many times in one scan.
    let mut seen = [[0u8; 6]; 64];
    let mut nseen = 0usize;
    while !thyra_kernel::timer::deadline_passed(deadline) {
        let frame = match wl.poll_frame(frames) {
            Err(e) => return thyra_kernel::kprintln!("wifi: scan poll failed: {e:?}"),
            Ok(None) => {
                thyra_kernel::sched::sleep(1);
                continue;
            }
            Ok(Some(f)) => f,
        };
        if frame.channel != CH_EVENT {
            continue;
        }
        let Some(ev) = Event::parse(&frames[frame.start..frame.end]) else {
            continue;
        };
        if ev.event_type != E_ESCAN_RESULT {
            continue;
        }
        if ev.status == 8 {
            // Partial result: one BSS per event.
            let d = frame.start + ev.data_start;
            if let Some(hit) = parse_escan_hit(&frames[d..d + ev.data_len]) {
                if seen[..nseen].contains(&hit.bssid) {
                    continue;
                }
                if nseen < seen.len() {
                    seen[nseen] = hit.bssid;
                    nseen += 1;
                }
                hits += 1;
                let ssid = core::str::from_utf8(&hit.ssid[..hit.ssid_len]).unwrap_or("<binary>");
                thyra_kernel::kprintln!(
                    "  {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}  {}",
                    hit.bssid[0], hit.bssid[1], hit.bssid[2],
                    hit.bssid[3], hit.bssid[4], hit.bssid[5],
                    if ssid.is_empty() { "<hidden>" } else { ssid },
                );
            }
        } else {
            return thyra_kernel::kprintln!("wifi: scan complete, {hits} networks");
        }
    }
    thyra_kernel::kprintln!("wifi: scan timed out after {hits} networks");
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

#[cfg(feature = "application")]
use application::spawn_all;
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "application", feature = "examples")))]
compile_error!("build through `cargo xtask` (or enable the `application` feature)");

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
