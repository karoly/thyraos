//! ThyraOS on the STM32H745I-DISCO: the Cortex-M4 side (core 1, cluster 1).
//!
//! Boots from flash bank 2 as an independent kernel instance. It has no
//! UART of its own: console bytes go into the shared-SRAM ring (SRAM3,
//! M4 alias 0x1004_0000) and the M7's log-pump thread forwards them to
//! the real console. Boot is two waits: the ring's magic (the M7 has
//! set the shared memory up) and then the boot gate (the M7 says run).

#![no_std]
#![no_main]

use thyra_kernel::ipc::ByteRing;
use thyra_kernel::BootInfo;

use board_current as board;

const LOG_RING: usize = board::SHARED_SRAM_M4.base + board::LOG_RING_OFF;
const SHARED_IPC: usize = board::SHARED_SRAM_M4.base + board::APP_IPC_OFF;

/// The M7 publishes our actual HCLK here before releasing the boot
/// handshake (it owns the clock tree; 200 MHz after PLL bring-up).
const M4_HZ_SLOT: usize = SHARED_IPC + 0x1000;

fn cpu_hz() -> u32 {
    let v = unsafe { core::ptr::read_volatile(M4_HZ_SLOT as *const u32) };
    if (1_000_000..=600_000_000).contains(&v) {
        v
    } else {
        64_000_000
    }
}

fn ring() -> &'static ByteRing {
    unsafe { ByteRing::at(LOG_RING) }
}

fn putc(b: u8) {
    ring().push(b);
}

// ---- Cross-core doorbell ---------------------------------------------------
// Mirror of the M7 side: line 1 interrupts the M4 (IRQ 7, unmasked in
// C2IMR1 only), line 0 rings the M7.

const EXTI_SWIER1: usize = 0x5800_0000 + 0x08;
const EXTI_C2IMR1: usize = 0x5800_0000 + 0xC0;
const EXTI_C2PR1: usize = 0x5800_0000 + 0xC8;
const MY_DOORBELL_LINE: u32 = 1 << 1;
const PEER_DOORBELL_LINE: u32 = 1 << 0;
const EXTI1_IRQ: usize = 7;

fn ring_m7() {
    unsafe {
        core::ptr::write_volatile(EXTI_SWIER1 as *mut u32, PEER_DOORBELL_LINE);
    }
}

fn doorbell_irq() {
    unsafe {
        core::ptr::write_volatile(EXTI_C2PR1 as *mut u32, MY_DOORBELL_LINE); // ack
    }
    thyra_kernel::ipc::doorbell_isr();
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(cpu_hz());
    unsafe {
        core::ptr::write_volatile(
            EXTI_C2IMR1 as *mut u32,
            core::ptr::read_volatile(EXTI_C2IMR1 as *const u32) | MY_DOORBELL_LINE,
        );
    }
    thyra_arch_armv7em::irq_register(EXTI1_IRQ, doorbell_irq);
}

// Which application provides the tasks (see [features] in Cargo.toml).
#[cfg(feature = "application")]
use application::spawn_all;
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "application", feature = "examples")))]
compile_error!("build through `cargo xtask` (or enable the `app` feature)");

/// Flash bank 2 (from the tree): this image's vector table.
const VECTOR_BASE: usize = board::M4_IMAGE_ADDR;

/// The boot gate: the M7 owns whether this core runs. `reboot` on this
/// kernel (and the peer's `core stop`) comes back through here, so a
/// restart lands in a fresh kernel only when the M7 says run.
const CORE_GATE: usize = SHARED_IPC + board::CORE_GATE_OFF;

fn restart() -> ! {
    thyra_arch_armv7em::restart(VECTOR_BASE)
}

#[no_mangle]
extern "C" fn kmain() -> ! {
    thyra_arch_armv7em::init_cpu(VECTOR_BASE); // flash bank 2
    // Wait for the M7 to initialize the shared ring before writing to
    // it, then for the explicit release: the M7 decides when this core
    // joins the system (`core stop` parks us right back here).
    while !ring().ready() {}
    while unsafe { core::ptr::read_volatile(CORE_GATE as *const u32) } != board::CORE_GATE_RUN {
        core::hint::spin_loop();
    }

    // Clock enables from this core go through the RCC_C2_* window so
    // they never race the M7's writes to the common registers.
    thyra_drivers::stm32h7::rcc::use_cpu2_view();

    thyra_kernel::console::register(putc);
    thyra_kernel::main(&BootInfo {
        arch: "armv7em",
        platform: "stm32h745i-disco/m4",
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        idle: thyra_arch_armv7em::wait_for_interrupt,
        park: thyra_arch_armv7em::park,
        reboot: restart,
        preemptive: true,
        measure_cpu_hz: thyra_drivers::stm32h7::cpuclk::measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 1,
        cluster_id: 1,
        shared_ipc: SHARED_IPC,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: ring_m7,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv7em::SCHED_API,
    })
}

/// Boot-time proof that the scheduler, SysTick and IPC wakeups work on
/// this (possibly soft-restarted) core: sleep across ticks, then report.
static HEARTBEAT: thyra_kernel::task::Task<2048> = thyra_kernel::task::Task::new();

fn heartbeat() {
    thyra_kernel::kprintln!("m4: heartbeat task running");
    let t0 = thyra_kernel::timer::ticks();
    thyra_kernel::sched::sleep_ms(500);
    let dt = thyra_kernel::timer::ticks().wrapping_sub(t0);
    thyra_kernel::kprintln!("m4: alive (slept 500 ms = {dt} ticks)");
}

fn platform_tasks() {
    HEARTBEAT.spawn("heartbeat", 1, heartbeat).unwrap();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC (m4): {info}");
    thyra_arch_armv7em::park()
}
