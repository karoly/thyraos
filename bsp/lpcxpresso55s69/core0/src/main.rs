//! ThyraOS on the NXP LPCXpresso55S69 (LPC55S69, Cortex-M33 core 0).
//!
//! Console: Flexcomm 0 as a USART on the LPC-Link2's virtual COM port
//! at 115200 8N1. The core runs on the 12 MHz FRO exactly as the boot
//! ROM leaves it; nothing here touches the clock tree yet, so the
//! first boot has as few unknowns as a first boot can.
//!
//! Run: `cargo xtask run lpc` (flashes via probe-rs over the on-board
//! LPC-Link2, which speaks CMSIS-DAP).

#![no_std]
#![no_main]

mod devices;

use core::sync::atomic::{AtomicU32, Ordering};

use board_current as board;
use thyra_drivers::lpc55::{iocon, syscon, usart::Usart};
use thyra_hal::{SerialRx, SerialTx};
use thyra_kernel::BootInfo;

const BAUD: u32 = 115_200;

/// What the core is actually clocked at, read from the selectors at
/// boot; the tree's figure is only the fallback.
static CPU_HZ: AtomicU32 = AtomicU32::new(board::CPU_HZ);

static mut UART: Usart = unsafe { Usart::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    // SAFETY: single console writer discipline is upheld by the kernel's
    // console lock; the driver itself is stateless MMIO.
    unsafe { (*core::ptr::addr_of_mut!(UART)).write_byte(b) }
}

fn console_init() {
    syscon::enable(syscon::FLEXCOMM0);
    syscon::flexcomm_clock(0, syscon::FlexcommClock::Fro12M);
    iocon::function(board::CONSOLE_RX.port, board::CONSOLE_RX.pin, board::CONSOLE_RX.af);
    unsafe { (*core::ptr::addr_of_mut!(UART)).init(board::CONSOLE.mmio.clock_hz, BAUD) };
    // TX pin last, so the line idles clean before the block drives it.
    iocon::function(board::CONSOLE_TX.port, board::CONSOLE_TX.pin, board::CONSOLE_TX.af);
}

fn usart_rx_irq() {
    // SAFETY: the ISR is the only reader of the RX side.
    while let Some(b) = unsafe { (*core::ptr::addr_of_mut!(UART)).read_byte() } {
        thyra_kernel::console::stdin_push(b);
    }
}

fn platform_tasks() {
    devices::register();
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(CPU_HZ.load(Ordering::Relaxed));
    // SAFETY: console UART is initialized by now.
    unsafe { (*core::ptr::addr_of_mut!(UART)).enable_rx_interrupt() };
    thyra_kernel::irq::register(board::CONSOLE_IRQ as usize, usart_rx_irq);
}

#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

#[no_mangle]
extern "C" fn kmain() -> ! {
    thyra_arch_armv7em::init_cpu(0x0000_0000);
    console_init();
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    // The clock the ROM handed over on, decoded from its own selectors
    // rather than assumed: the tick is armed from this.
    let (hz, (a, b, div)) = syscon::main_clock_hz();
    match hz {
        Some(hz) => {
            CPU_HZ.store(hz, Ordering::Relaxed);
            thyra_kernel::kprintln!(
                "clocks: cpu {} MHz (MAINCLKSELA {a}, MAINCLKSELB {b}, AHBCLKDIV {div})",
                hz / 1_000_000
            );
        }
        None => thyra_kernel::kprintln!(
            "clocks: selectors A {a} B {b} div {div} not decoded; assuming {} MHz",
            board::CPU_HZ / 1_000_000
        ),
    }
    thyra_kernel::main(&BootInfo {
        arch: "armv8m",
        platform: "lpcxpresso55s69",
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        idle: thyra_arch_armv7em::wait_for_interrupt,
        park: thyra_arch_armv7em::park,
        reboot: thyra_arch_armv7em::reboot,
        preemptive: true,
        measure_cpu_hz: thyra_arch_armv7em::measure_cpu_hz,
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
