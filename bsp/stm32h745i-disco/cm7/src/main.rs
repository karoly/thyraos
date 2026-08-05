//! ThyraOS on the STM32H745I-DISCO (Cortex-M7 core).
//!
//! Console is USART3 on PB10/PB11, which the board hardwires to the
//! ST-LINK V3E virtual COM port: the kernel log appears directly on
//! /dev/ttyACM0 at 460800. Runs on the reset-default 64 MHz HSI; SysTick
//! drives the kernel tick. Flash bank 2 should hold the CM4 parking stub
//! (see tools/disco-uart-bridge) so the second core stays quiet.
//!
//! Run: `cargo xtask run disco` (flashes via the DIS_H745XI drive)

#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};

mod cache;
mod clocks;

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_drivers::stm32_usart::Stm32Usart;
use thyra_kernel::ipc::ByteRing;
use thyra_kernel::{sched, BootInfo};

use board_stm32h745i_disco as board;

const LOG_RING: usize = board::SHARED_SRAM.base + board::LOG_RING_OFF;
const SHARED_IPC: usize = board::SHARED_SRAM.base + board::APP_IPC_OFF;

const BAUD: u32 = 460_800;
/// CPU clock as configured by `clocks::init` (SysTick source).
static CPU_HZ: AtomicU32 = AtomicU32::new(64_000_000);
/// Fixed shared-SRAM slot where the CM7 publishes the CM4's clock.
const CM4_HZ_SLOT: usize = SHARED_IPC + 0x1000;

static UART: Stm32Usart = unsafe { Stm32Usart::from_node(&board::CONSOLE) };

fn putc(b: u8) {
    UART.write_byte(b);
}

/// Console bring-up entirely from the device tree: clock the USART, route
/// its pins per the board's `PinRef`s, program the baud from the node.
fn console_init(pclk1_hz: u32) {
    thyra_drivers::stm32h7::rcc::enable(thyra_drivers::stm32h7::rcc::APB1LENR, 18); // USART3EN
    thyra_drivers::stm32h7::gpio::Pin::from_ref(board::CONSOLE_TX)
        .into_alternate(board::CONSOLE_TX.af);
    thyra_drivers::stm32h7::gpio::Pin::from_ref(board::CONSOLE_RX)
        .into_alternate(board::CONSOLE_RX.af);
    UART.init(pclk1_hz, BAUD);
}

// ---- Cross-core doorbell ---------------------------------------------------
// EXTI software-triggered lines as inter-core doorbells: line 0 interrupts
// the CM7 (IRQ 6, unmasked in C1IMR1 only), line 1 interrupts the CM4.
// SWIER1 writes are set-only, so both cores can ring without RMW races.

const EXTI_RTSR1: usize = 0x5800_0000 + 0x00;
const EXTI_SWIER1: usize = 0x5800_0000 + 0x08;
const EXTI_C1IMR1: usize = 0x5800_0000 + 0x80;
const EXTI_C1PR1: usize = 0x5800_0000 + 0x88;
const MY_DOORBELL_LINE: u32 = 1 << 0;
const PEER_DOORBELL_LINE: u32 = 1 << 1;
const EXTI0_IRQ: usize = 6;
const USART3_IRQ: usize = 39;

fn ring_cm4() {
    unsafe {
        write_volatile(EXTI_SWIER1 as *mut u32, PEER_DOORBELL_LINE);
    }
}

fn usart3_irq() {
    while let Some(b) = UART.read_byte() {
        thyra_kernel::console::stdin_push(b);
    }
    UART.clear_errors();
}

fn doorbell_irq() {
    unsafe {
        write_volatile(EXTI_C1PR1 as *mut u32, MY_DOORBELL_LINE); // ack
    }
    thyra_kernel::ipc::doorbell_isr();
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(CPU_HZ.load(Ordering::Relaxed));
    unsafe {
        // H7 EXTI: software triggers pass through the edge logic, so the
        // rising-trigger enable must be set even for SWIER-only lines.
        // Set both doorbell lines here (RTSR is shared, boot-once, and
        // doing it on one core avoids a cross-core RMW race).
        write_volatile(
            EXTI_RTSR1 as *mut u32,
            read_volatile(EXTI_RTSR1 as *const u32) | MY_DOORBELL_LINE | PEER_DOORBELL_LINE,
        );
        write_volatile(
            EXTI_C1IMR1 as *mut u32,
            read_volatile(EXTI_C1IMR1 as *const u32) | MY_DOORBELL_LINE,
        );
    }
    thyra_arch_armv7em::irq_register(EXTI0_IRQ, doorbell_irq);
    UART.enable_rx_interrupt();
    thyra_arch_armv7em::irq_register(USART3_IRQ, usart3_irq);
}

// ---- CM4 log pump ----------------------------------------------------------
// The CM4 kernel writes its console into the shared SRAM3 ring; this thread
// forwards complete lines to the UART so both cores share one console.

static LOG_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn log_pump() {
    let ring = unsafe { ByteRing::at(LOG_RING) };
    let mut line = [0u8; 160];
    let mut n = 0;
    loop {
        while let Some(b) = ring.pop() {
            line[n] = b;
            n += 1;
            if b == b'\n' || n == line.len() {
                thyra_kernel::console::emit_raw(&line[..n]);
                n = 0;
            }
        }
        sched::sleep(2);
    }
}

fn platform_tasks() {
    LOG_PUMP.spawn("log-pump", 3, log_pump).unwrap();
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
    thyra_arch_armv7em::init_cpu(0x0800_0000);
    let clk = clocks::init();
    CPU_HZ.store(clk.cpu_hz, Ordering::Relaxed);
    console_init(clk.pclk1_hz);
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::kprintln!(
        "clocks: cpu {} MHz, apb1 {} MHz, cm4 {} MHz{}",
        clk.cpu_hz / 1_000_000,
        clk.pclk1_hz / 1_000_000,
        clk.cm4_hz / 1_000_000,
        if clk.cpu_hz == 64_000_000 { " (HSI fallback!)" } else { "" },
    );
    cache::enable();
    thyra_kernel::kprintln!("caches: I+D on, SRAM3 non-cacheable via MPU");
    // Zero the app scratch/flag area (SRAM3 survives reset; stale flags
    // must not leak into this boot), publish the CM4's clock, then release
    // its boot handshake (it spins on the ring magic, so it always reads
    // final values).
    unsafe {
        for off in (0x1004..0x1800usize).step_by(4) {
            core::ptr::write_volatile((SHARED_IPC + off) as *mut u32, 0);
        }
        core::ptr::write_volatile(CM4_HZ_SLOT as *mut u32, clk.cm4_hz);
        ByteRing::at(LOG_RING).reset();
        // Release the CM4's boot gate: this core owns whether the peer
        // runs (default policy: yes; `core stop` takes it back).
        core::ptr::write_volatile(
            (SHARED_IPC + board::CORE_GATE_OFF) as *mut u32,
            board::CORE_GATE_RUN,
        );
    }
    thyra_kernel::main(&BootInfo {
        arch: "armv7em",
        platform: "stm32h745i-disco/cm7",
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
        core_id: 0,
        cluster_id: 0,
        shared_ipc: SHARED_IPC,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: ring_cm4,
        app_tasks: spawn_all,
        platform_tasks,
        sched_api: thyra_arch_armv7em::SCHED_API,
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_armv7em::park()
}
