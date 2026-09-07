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

/// This core's side of the MU, the doorbell to the A7. Same address
/// from here as from there: the two cores see this block identically,
/// which was checked by reading it from each.
///
/// SAFETY: the address comes from the board's device tree.
static MU: thyra_drivers::imx7::mu::Mu =
    unsafe { thyra_drivers::imx7::mu::Mu::new(board::MU_B.base) };

/// The doorbell both sides use. Its meaning is "look at shared memory".
const DOORBELL: u32 = 0;

/// Doorbells taken. Evidence rather than inference: a doorbell that is
/// never cleared is level-triggered into a permanent storm, and a
/// storm looks from the other core exactly like a fast machine.
static DOORBELLS_TAKEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The A7 rang. Clear it and let the IPC layer wake whoever was waiting.
fn mu_doorbell() {
    DOORBELLS_TAKEN.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    MU.ack_all();
    thyra_kernel::ipc::doorbell_isr();
}

thyra_cmd::command!("mu", "mu: this core's side of the doorbell", |_| {
    let (sr, cr) = MU.raw();
    thyra_kernel::kprintln!(
        "  side B at {:#010x}: SR {sr:#010x} CR {cr:#010x}",
        board::MU_B.base
    );
    thyra_kernel::kprintln!(
        "  doorbells taken: {}",
        DOORBELLS_TAKEN.load(core::sync::atomic::Ordering::Relaxed)
    );
});

/// Tell the A7 to look at shared memory. This is `BootInfo::ipc_notify`.
fn ring_a7() {
    MU.ring(DOORBELL);
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(CPU_HZ);
    // The A7 owns the MU's clock and opens it before releasing this
    // core, so there is nothing to do here but clear anything left
    // ringing and start listening. The interrupt number is this core's
    // own: the NVIC counts peripheral interrupts where the A7's GIC
    // counts from 32, so the same block is line 97 here and INTID 120
    // there.
    MU.ack_all();
    MU.listen(DOORBELL);
    if let Some(irq) = board::MU_B.irq {
        thyra_arch_armv7em::irq_register(irq as usize, mu_doorbell);
    }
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
        ipc_notify: Some(ring_a7),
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
