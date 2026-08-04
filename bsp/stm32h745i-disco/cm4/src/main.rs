//! ThyraOS on the STM32H745I-DISCO — the Cortex-M4 side (core 1, cluster 1).
//!
//! Boots from flash bank 2 as an independent kernel instance. It has no
//! UART of its own: console bytes go into the shared-SRAM ring (SRAM3,
//! CM4 alias 0x1004_0000) and the CM7's log-pump thread forwards them to
//! the real console. Waiting for the ring's magic doubles as the boot
//! handshake with the CM7.

#![no_std]
#![no_main]

use thyra_kernel::ipc::ByteRing;
use thyra_kernel::BootInfo;

use board_stm32h745i_disco as board;

const LOG_RING: usize = board::SHARED_SRAM_CM4.base + board::LOG_RING_OFF;
const SHARED_IPC: usize = board::SHARED_SRAM_CM4.base + board::APP_IPC_OFF;

/// The CM7 publishes our actual HCLK here before releasing the boot
/// handshake (it owns the clock tree; 200 MHz after PLL bring-up).
const CM4_HZ_SLOT: usize = SHARED_IPC + 0x1000;

fn cpu_hz() -> u32 {
    let v = unsafe { core::ptr::read_volatile(CM4_HZ_SLOT as *const u32) };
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
// Mirror of the CM7 side: line 1 interrupts the CM4 (IRQ 7, unmasked in
// C2IMR1 only), line 0 rings the CM7.

const EXTI_SWIER1: usize = 0x5800_0000 + 0x08;
const EXTI_C2IMR1: usize = 0x5800_0000 + 0xC0;
const EXTI_C2PR1: usize = 0x5800_0000 + 0xC8;
const MY_DOORBELL_LINE: u32 = 1 << 1;
const PEER_DOORBELL_LINE: u32 = 1 << 0;
const EXTI1_IRQ: usize = 7;

fn ring_cm7() {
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

#[no_mangle]
extern "C" fn kmain() -> ! {
    thyra_arch_armv7em::init_cpu(0x0810_0000); // flash bank 2
    // Wait for the CM7 to initialize the shared ring before writing to it.
    while !ring().ready() {}

    thyra_kernel::console::register(putc);
    thyra_kernel::main(&BootInfo {
        arch: "armv7em",
        platform: "stm32h745i-disco/cm4",
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        idle: thyra_arch_armv7em::wait_for_interrupt,
        park: thyra_arch_armv7em::park,
        reboot: thyra_arch_armv7em::reboot,
        preemptive: true,
        measure_cpu_hz: thyra_drivers::stm32h7::cpuclk::measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 1,
        cluster_id: 1,
        shared_ipc: SHARED_IPC,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: ring_cm7,
        app_tasks: spawn_all,
        platform_tasks: no_platform_tasks,
        sched_api: thyra_arch_armv7em::SCHED_API,
    })
}

fn no_platform_tasks() {}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC (cm4): {info}");
    thyra_arch_armv7em::park()
}
