//! ThyraOS on the i.MX7D's Cortex-M4: the second core class of the
//! PICO-PI, running its own kernel instance from DDR.
//!
//! No UART of its own: console bytes go into the non-coherent log ring
//! at `board::M4_LOG_RING_ADDR` (this side writes uncached; the A7's pump
//! invalidates and forwards). Waiting for the ring's magic is the boot
//! handshake: the A7 zeroes the ring, copies this image into place,
//! plants SP/PC at the boot location and releases us through the SRC.
//!
//! Core clock MEASURED at 240 MHz (the part's rated M4 speed, already
//! configured by the boot chain): with the tick first configured for
//! an assumed 24 MHz, the heartbeat cadence ran 9.8x fast against the
//! host's wall clock; 240 MHz makes it exact.

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::ncring::NcRing;
use thyra_kernel::BootInfo;

/// From the tree's core table (the measured 240 MHz lives in
/// board.dts, stated once): the M4 row by its symbolic id.
const CPU_HZ: u32 = board::CPUS[board::cpu::M4 as usize].mhz * 1_000_000;

static RING: NcRing = unsafe { NcRing::at(board::M4_LOG_RING_ADDR) };

fn putc(b: u8) {
    RING.push(b);
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(CPU_HZ);
}


/// Cadence beacon: prints every 500 of its OWN ticks. Captured against
/// wall clock on the A7 side, this measures the real M4 core clock
/// (tick rate scales linearly with the actual CPU_HZ vs the assumed).
static HEARTBEAT: thyra_kernel::task::Task<2048> = thyra_kernel::task::Task::new();

fn heartbeat() {
    let mut n = 0u32;
    loop {
        thyra_kernel::sched::sleep(500);
        n += 1;
        thyra_kernel::kprintln!("beat {n} at tick {}", thyra_kernel::timer::ticks());
    }
}

// This image's default app is the shell (the A7 `connect`s into it).
thyra_kernel::default_app!("shell", thyra_shell::spawn_hook);

fn platform_tasks() {
    // The peer half of the AMP services (the `ps` responder, the
    // control channel, the prime worker) is registered by
    // thyra-platform. Nothing else in this image names that crate, so
    // without this the linker never takes those objects and the core
    // comes up unable to answer anything.
    thyra_platform::anchor();
    HEARTBEAT.spawn("heartbeat", 1, heartbeat).unwrap();
}

#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

#[no_mangle]
extern "C" fn kmain() -> ! {
    // First evidence of life, before ANY kernel machinery: three raw
    // bytes into the ring (the A7 zeroed and published it before
    // releasing us, so `ready` is already true on a healthy boot).
    thyra_arch_armv7em::init_cpu(board::M4_IMAGE_ADDR);
    while !RING.ready() {}
    for b in *b"M4\n" {
        RING.push(b);
    }

    thyra_kernel::console::register(putc);
    thyra_kernel::main(&BootInfo {
        arch: "armv7em",
        platform: "pico-pi-imx7/m4",
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        idle: thyra_arch_armv7em::wait_for_interrupt,
        park: thyra_arch_armv7em::park,
        reboot: restart,
        preemptive: true,
        measure_cpu_hz: thyra_arch_armv7em::measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 2,
        cluster_id: 1,
        // The A7 maps this window non-cacheable; this core has no data
        // cache, so both see the same bytes with no maintenance.
        shared_ipc: board::M4_IPC_ADDR,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: None,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv7em::SCHED_API,
    })
}

/// Restart this core's image (the soft-reset primitive proven on the
/// DISCO M4); with the gate being SRC-held reset rather than a spin
/// loop, a restart lands back at our own vector table in DDR.
fn restart() -> ! {
    thyra_arch_armv7em::restart(board::M4_IMAGE_ADDR)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC (m4): {info}");
    thyra_arch_armv7em::park()
}
