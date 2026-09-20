//! ThyraOS on the STM32H745's Cortex-M7 core, on whichever board the
//! build selects (`bsp/<board>`, the crate's board feature).
//!
//! Console is USART3 on the board's `CONSOLE` pins at 460800 (the
//! DISCO hardwires it to the ST-LINK V3E virtual COM port). Runs on the reset-default 64 MHz HSI; SysTick
//! drives the kernel tick. Flash bank 2 should hold the M4 parking stub
//! (see tools/disco-uart-bridge) so the second core stays quiet.
//!
//! Run: `cargo xtask run disco` (flashes via the DIS_H745XI drive)

#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};

mod cache;
mod clocks;
mod devices;

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_drivers::stm32_usart::Stm32Usart;
use thyra_kernel::ipc::ByteRing;
use thyra_kernel::{sched, BootInfo};

// Pull thyra-platform (the file and device userland, and the root
// mount) into this image: its commands and tasks self-register through
// linker sections, which the linker keeps only if the crate is
// referenced from here.
#[used]
static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

use board_current as board;

const LOG_RING: usize = board::SHARED_SRAM.base + board::LOG_RING_OFF;
const SHARED_IPC: usize = board::SHARED_SRAM.base + board::APP_IPC_OFF;

const BAUD: u32 = 460_800;
/// CPU clock as configured by `clocks::init` (SysTick source).
static CPU_HZ: AtomicU32 = AtomicU32::new(64_000_000);
/// Fixed shared-SRAM slot where the M7 publishes the M4's clock.
const M4_HZ_SLOT: usize = SHARED_IPC + 0x1000;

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
// HSEM release notifications as inter-core doorbells: semaphore 31
// rings the M4, semaphore 30 rings the M7 (a take+release pulse; the
// listening core arms the semaphore in its IER and takes the HSEM
// interrupt). This is the part's one true inter-processor interrupt.
// Two designs died before it, both on silicon: EXTI lines 0/1 also
// listen to PA0/PA1, and the day PA1 became ETH_RX_CLK the M4
// drowned in a 25 MHz interrupt storm; the dedicated inter-core EXTI
// lines 82/84 pend but never interrupt, because they are WFE wakeup
// events, not NVIC sources (RM0399's SEV wakeup note).

const HSEM_C1IER: usize = 0x5802_6400 + 0x100;
const HSEM_C1ICR: usize = 0x5802_6400 + 0x104;
const RING_M7_SEM: usize = 30;
const RING_M4_SEM: usize = 31;
const DOORBELL_IRQ: usize = 125; // HSEM1 (the CM7's HSEM interrupt)
const USART3_IRQ: usize = 39;

fn ring_m4() {
    // The peer's own release still notifies if this take loses a race.
    thyra_drivers::stm32h7::hsem::try_take(RING_M4_SEM);
    thyra_drivers::stm32h7::hsem::release(RING_M4_SEM);
}

fn usart3_irq() {
    while let Some(b) = UART.read_byte() {
        thyra_kernel::console::stdin_push(b);
    }
    UART.clear_errors();
}

fn doorbell_irq() {
    unsafe {
        write_volatile(HSEM_C1ICR as *mut u32, 1 << RING_M7_SEM); // ack
    }
    thyra_kernel::ipc::doorbell_isr();
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(CPU_HZ.load(Ordering::Relaxed));
    unsafe {
        // Listen for our semaphore's release; each core owns its own
        // IER, so there is no cross-core RMW race to dodge here.
        thyra_drivers::stm32h7::rcc::enable(thyra_drivers::stm32h7::rcc::AHB4ENR, 25); // HSEMEN
        write_volatile(
            HSEM_C1IER as *mut u32,
            read_volatile(HSEM_C1IER as *const u32) | (1 << RING_M7_SEM),
        );
    }
    thyra_arch_armv7em::irq_register(DOORBELL_IRQ, doorbell_irq);
    UART.enable_rx_interrupt();
    thyra_arch_armv7em::irq_register(USART3_IRQ, usart3_irq);
}

// ---- M4 log pump ----------------------------------------------------------
// The M4 kernel writes its console into the shared SRAM3 ring; this thread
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
    // The chip's devices, then the board's own (its eMMC), so `/dev`,
    // `mount` and disk-loaded programs work in every image.
    devices::register();
    board::register_devices();
}

// Which application provides the tasks (see [features] in Cargo.toml).
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

/// Zero the AXI SRAM window this image places statics in.
///
/// The reset handler clears one contiguous `.bss`, which is the DTCM's;
/// `.axi_bss` lives at a different address and would otherwise start
/// life as whatever the last power cycle left there. A `Task` slot
/// reads its own `taken` flag before anything else, so the difference
/// between zeroed and not is a stack handed out twice.
fn zero_axi_bss() {
    extern "C" {
        static mut __axi_bss_start: u8;
        static mut __axi_bss_end: u8;
    }
    // SAFETY: the span is this image's own, given by the linker script,
    // and nothing has run that could hold a reference into it.
    unsafe {
        let start = core::ptr::addr_of_mut!(__axi_bss_start);
        let end = core::ptr::addr_of_mut!(__axi_bss_end);
        let len = end as usize - start as usize;
        core::ptr::write_bytes(start, 0, len);
    }
}

#[no_mangle]
extern "C" fn kmain() -> ! {
    thyra_arch_armv7em::init_cpu(0x0800_0000);
    zero_axi_bss();
    let clk = clocks::init();
    CPU_HZ.store(clk.cpu_hz, Ordering::Relaxed);
    console_init(clk.pclk1_hz);
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::kprintln!(
        "clocks: cpu {} MHz, apb1 {} MHz, m4 {} MHz{}",
        clk.cpu_hz / 1_000_000,
        clk.pclk1_hz / 1_000_000,
        clk.m4_hz / 1_000_000,
        if clk.cpu_hz == 64_000_000 { " (HSI fallback!)" } else { "" },
    );
    cache::enable();
    thyra_kernel::kprintln!("caches: I+D on, SRAM3 non-cacheable via MPU");
    // Zero the app scratch/flag area (SRAM3 survives reset; stale flags
    // must not leak into this boot), publish the M4's clock, then release
    // its boot handshake (it spins on the ring magic, so it always reads
    // final values).
    unsafe {
        for off in (0x1004..0x1800usize).step_by(4) {
            core::ptr::write_volatile((SHARED_IPC + off) as *mut u32, 0);
        }
        core::ptr::write_volatile(M4_HZ_SLOT as *mut u32, clk.m4_hz);
        ByteRing::at(LOG_RING).reset();
        // Release the M4's boot gate: this core owns whether the peer
        // runs (default policy: yes; `core stop` takes it back).
        core::ptr::write_volatile(
            (SHARED_IPC + board::CORE_GATE_OFF) as *mut u32,
            board::CORE_GATE_RUN,
        );
    }
    thyra_kernel::main(&BootInfo {
        arch: "armv7em",
        platform: board::BOARD,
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
        ipc_notify: Some(ring_m4),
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
