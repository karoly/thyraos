//! ThyraOS on the Infineon XMC4700 Relax Kit (single Cortex-M4F).
//!
//! Console: USIC0_CH0 → the on-board J-Link's virtual COM at 115200 8N1
//! (note: 115200 here, not the DISCO's 460800). Runs the 24 MHz boot
//! clock; PLL bring-up to 144 MHz is a follow-up.
//!
//! Run: `cargo xtask run xmc` (flashes via probe-rs over the J-Link OB).

#![no_std]
#![no_main]

use core::ptr::write_volatile;

use board_xmc4700_relax as board;
use thyra_drivers::xmc4::{gpio, scu, usic_uart::UsicUart};
use thyra_hal::{SerialRx, SerialTx};
use thyra_kernel::BootInfo;

const BAUD: u32 = 115_200;

static mut UART: UsicUart = unsafe { UsicUart::new(0x4003_0000) };

fn putc(b: u8) {
    // SAFETY: single console writer discipline is upheld by the kernel's
    // console lock; the driver itself is stateless MMIO.
    unsafe { (*core::ptr::addr_of_mut!(UART)).write_byte(b) }
}

fn console_init() {
    scu::enable(scu::PERIPH_USIC0);
    gpio::Pin::from_ref(board::CONSOLE_RX).set_mode(gpio::Mode::InputTristate);
    unsafe {
        (*core::ptr::addr_of_mut!(UART)).init(
            board::CONSOLE.mmio.clock_hz,
            BAUD,
            board::CONSOLE_DX0_SOURCE,
        );
    }
    // TX pin last, so the line idles clean before the USIC drives it.
    gpio::Pin::from_ref(board::CONSOLE_TX).set_mode(gpio::Mode::Alt(board::CONSOLE_TX.af));
}

/// USIC0 service-request line 0 — receive events (XMC4700 vector table).
const USIC0_SR0_IRQ: usize = 84;

fn usic_rx_irq() {
    // SAFETY: the ISR is the only reader of the RX side.
    while let Some(b) = unsafe { (*core::ptr::addr_of_mut!(UART)).read_byte() } {
        thyra_kernel::console::stdin_push(b);
    }
}

fn platform_tasks() {}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(board::PERIPH_HZ);
    // SAFETY: console UART is initialized by now.
    unsafe { (*core::ptr::addr_of_mut!(UART)).enable_rx_interrupt() };
    thyra_kernel::irq::register(USIC0_SR0_IRQ, usic_rx_irq);
}

fn no_notify() {}

#[cfg(feature = "application")]
use application::spawn_all;
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "application", feature = "examples")))]
compile_error!("build through `cargo xtask` (or enable the `application` feature)");

#[no_mangle]
extern "C" fn kmain() -> ! {
    // The boot ROM leaves VTOR at its own table; point it at ours.
    unsafe { write_volatile(0xE000_ED08 as *mut u32, 0x0800_0000) };
    console_init();
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "armv7em",
        platform: "xmc4700-relax",
        dtb: 0,
        irq_init,
        idle: thyra_arch_armv7em::wait_for_interrupt,
        park: thyra_arch_armv7em::park,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: 0,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: no_notify,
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
