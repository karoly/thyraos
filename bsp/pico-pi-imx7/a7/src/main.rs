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
