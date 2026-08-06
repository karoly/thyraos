//! ThyraOS on the Thingy:53 network core (nRF5340 net core, Cortex-M33,
//! cluster 1). It owns the 2.4 GHz radio; the application core releases
//! it from reset at boot.
//!
//! No console of its own: like the DISCO's M4, it writes its log into a
//! ByteRing in shared RAM (the top of the application core's RAM, which
//! it reaches as a secure external-domain master) and the app core's
//! log-pump forwards it to RTT. Runs at the reset-default 64 MHz.

#![no_std]
#![no_main]

use board_current as board;
use thyra_kernel::ipc::ByteRing;
use thyra_kernel::BootInfo;

const LOG_RING: usize = board::SHARED_RING.base + board::LOG_RING_OFF;

fn ring() -> &'static ByteRing {
    unsafe { ByteRing::at(LOG_RING) }
}

fn putc(b: u8) {
    ring().push(b);
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(board::CPU_HZ);
}

fn measure_cpu_hz() -> u32 {
    0
}

fn no_notify() {}

/// The net core carries no loadable application yet; its work lives in
/// `platform_tasks` (the radio). App tasks are a no-op.
fn spawn_all(_: thyra_kernel::task::CoreId, _: thyra_kernel::task::ClusterId) {}

#[no_mangle]
extern "C" fn kmain() -> ! {
    thyra_arch_armv7em::init_cpu(board::NET_IMAGE_ADDR);
    // Wait for the app core to bring the shared ring up before writing.
    while !ring().ready() {}
    thyra_kernel::console::register(putc);
    thyra_kernel::kprintln!("net: M33_NET online (cluster 1, radio core)");
    thyra_kernel::main(&BootInfo {
        arch: "armv8m",
        platform: "thingy53/net",
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        idle: thyra_arch_armv7em::wait_for_interrupt,
        park: thyra_arch_armv7em::park,
        reboot: thyra_arch_armv7em::reboot,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 1,
        cluster_id: 1,
        shared_ipc: 0,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: no_notify,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv7em::SCHED_API,
    })
}

/// Proof the net-core kernel schedules: a heartbeat like the M4's.
static HEARTBEAT: thyra_kernel::task::Task<2048> = thyra_kernel::task::Task::new();

fn heartbeat() {
    let mut n = 0u32;
    loop {
        thyra_kernel::kprintln!("net: alive, beat {n}");
        n += 1;
        thyra_kernel::sched::sleep_ms(1000);
    }
}

fn platform_tasks() {
    HEARTBEAT.spawn("net-beat", 2, heartbeat).unwrap();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC (net): {info}");
    thyra_arch_armv7em::park()
}
