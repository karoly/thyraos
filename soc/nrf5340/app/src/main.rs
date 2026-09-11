//! ThyraOS on the nRF5340 application core (Cortex-M33 running
//! Secure), on whichever board the build selects (`bsp/<board>`, the
//! crate's board feature). The board's `devices.rs` must provide an
//! `early()` besides `register()`: it runs before the network core is
//! released, for what the radio needs set (supplies, a front-end
//! module) before its first transmission.
//!
//! Console: RTT. The board's debug header carries SWD only, so the
//! kernel log rides a RAM ring the probe reads behind the CPU's back,
//! and shell keystrokes arrive the same way. No UART, no pins, no
//! clocks: the console works from the first instruction after
//! `rtt::init`.
//!
//! Clock: the reset default, HFCLK128M through the divide-by-two, so
//! 64 MHz. SysTick runs from the CPU clock.
//!
//! Run: `cargo xtask run thingy --example shell` (flashes over the
//! J-Link), then attach an RTT client for the console.

#![no_std]
#![no_main]

mod devices;

use board_current as board;
use thyra_drivers::rtt;
use thyra_kernel::ipc::ByteRing;
use thyra_kernel::BootInfo;

// Pull thyra-platform in: its commands and tasks self-register through
// linker sections, which the linker keeps only if the crate is
// referenced. This kernel drives no storage, so what it mounts at `/`
// is the read-only volume its tree declares and this build links in.
#[used]
static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

fn putc(b: u8) {
    rtt::putc(b);
}

const LOG_RING: usize = board::SHARED_SRAM.base + board::LOG_RING_OFF;

/// Release the network core: mark its external-domain bus transactions
/// Secure (so it reaches the shared ring in our RAM) and clear the
/// force-off latch. SPU EXTDOMAIN[0].PERM.SECATTR = Secure (bit 4);
/// RESET.NETWORK.FORCEOFF at 0x5000_5614.
fn release_net_core() {
    const SPU_EXTDOMAIN0_PERM: usize = 0x5000_3440;
    const RESET_NETWORK_FORCEOFF: usize = 0x5000_5614;
    unsafe {
        core::ptr::write_volatile(SPU_EXTDOMAIN0_PERM as *mut u32, 1 << 4);
        core::ptr::write_volatile(RESET_NETWORK_FORCEOFF as *mut u32, 0);
    }
}

/// Forward the network core's log ring to the console, like the DISCO's
/// M7 pumps the M4. Complete lines keep the two cores' output legible.
static LOG_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn log_pump() {
    let ring = unsafe { ByteRing::at(LOG_RING) };
    loop {
        while let Some(b) = ring.pop() {
            putc(b);
        }
        thyra_kernel::sched::sleep_ms(5);
    }
}

/// Silent liveness breadcrumb: a RAM counter in the shared region,
/// bumped every 100 ms. Post-mortem (a probe reading RAM), its value
/// dates a death to within 100 ms; today it convicted the WFI freeze.
static HEARTBEAT: thyra_kernel::task::Task<2048> = thyra_kernel::task::Task::new();

fn heartbeat() {
    let tick = (board::SHARED_SRAM.base + board::BATT_MAILBOX_OFF + 16) as *mut u32;
    let mut n = 0u32;
    loop {
        n += 1;
        unsafe { core::ptr::write_volatile(tick, n) };
        thyra_kernel::sched::sleep_ms(100);
    }
}

/// Shell keystrokes arrive via the RTT down buffer; nothing
/// interrupts on it, so a task pumps it into stdin.
static RTT_IN: thyra_kernel::task::Task<2048> = thyra_kernel::task::Task::new();

fn rtt_in_pump() {
    loop {
        while let Some(b) = rtt::try_read() {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep_ms(10);
    }
}

fn platform_tasks() {
    RTT_IN.spawn("rtt-in", 3, rtt_in_pump).unwrap();
    LOG_PUMP.spawn("log-pump", 3, log_pump).unwrap();
    HEARTBEAT.spawn("heartbeat", 4, heartbeat).unwrap();
    // The console entry, then the board's own devices (its flash, its
    // battery gauge) so `/dev`, `mount` and disk-loaded programs work
    // in every image, as on other boards.
    devices::register();
    board::register_devices();
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(board::CPU_HZ);
}

/// Idle must NOT execute WFI on this SoC: sleep stops the CPU clock
/// and SysTick (the kernel's only tick) freezes with it, so the first
/// quiet idle period is a sleep nothing ever ends. Both cores froze
/// ~150 ms after every standalone boot exactly this way, while an
/// attached debugger (which keeps the core clocked through WFI) made
/// the same firmware look healthy for hours. Spinning costs a few mA;
/// the real cure is a tick source that survives sleep (RTC or TIMER),
/// tracked as follow-up work.
fn idle_spin() {}

/// No independent reference to measure the core clock against yet;
/// zero means "not measured" (lscore prints a dash).
fn measure_cpu_hz() -> u32 {
    0
}


#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

#[no_mangle]
extern "C" fn kmain() -> ! {
    thyra_arch_armv7em::init_cpu(0x0000_0000);
    rtt::init();
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::kprintln!("clocks: cpu {} MHz (reset tree), console RTT", board::CPU_HZ / 1_000_000);
    // Standalone-death forensics: why did the last reset happen
    // (RESETREAS is sticky; clear after reading), and how many boots
    // has this power cycle seen (a RAM word soft resets do not touch;
    // a climbing count is a boot loop).
    unsafe {
        const RESETREAS: usize = 0x5000_5400;
        let reas = core::ptr::read_volatile(RESETREAS as *const u32);
        core::ptr::write_volatile(RESETREAS as *mut u32, reas);
        let boots = (board::SHARED_SRAM.base + board::BATT_MAILBOX_OFF + 8) as *mut u32;
        let n = core::ptr::read_volatile(boots).wrapping_add(1);
        core::ptr::write_volatile(boots, n);
        thyra_kernel::kprintln!("boot: resetreas {reas:#x}, boot #{n} this power cycle");
    }
    // Bring the shared log ring up (consumer side) and release the
    // network core into it. The board's early setup first (its
    // supplies, its RF front-end), so the very first advertisement the
    // net core sends actually reaches the air.
    board::devices::early();
    unsafe { ByteRing::at(LOG_RING).reset() };
    // The battery mailbox is plain uninitialized RAM until the gauge's
    // first sample; clear it so the net core cannot mistake stale bits
    // for a reading.
    unsafe {
        core::ptr::write_volatile((board::SHARED_SRAM.base + board::BATT_MAILBOX_OFF) as *mut u32, 0)
    };
    release_net_core();
    thyra_kernel::kprintln!("net core released (radio core, cluster 1)");
    thyra_kernel::main(&BootInfo {
        arch: "armv8m",
        platform: board::BOARD,
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        idle: idle_spin,
        park: thyra_arch_armv7em::park,
        reboot: thyra_arch_armv7em::reboot,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: 0,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: None,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv7em::SCHED_API,
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_armv7em::park()
}
