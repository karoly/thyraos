//! ThyraOS on the Infineon XMC4700 (single Cortex-M4F), on whichever
//! board the build selects (`bsp/<board>`, the crate's board feature).
//!
//! Console: USIC0_CH0 on the board's `CONSOLE` pins at 115200 8N1
//! (note: 115200 here, not the DISCO's 460800). `clocks::init` takes the
//! system to 144 MHz from the PLL; if that fails the kernel stays on the
//! boot clock and says so.
//!
//! Run: `cargo xtask run xmc` (flashes via probe-rs over the J-Link OB).

#![no_std]
#![no_main]

mod clocks;
mod devices;

use core::sync::atomic::{AtomicU32, Ordering};

use board_current as board;
use thyra_drivers::xmc4::{ccu4, gpio, scu, usic_uart::UsicUart};
use thyra_hal::{SerialRx, SerialTx};
use thyra_kernel::BootInfo;

// Pull thyra-platform (the file and device userland, and the root
// mount) into this image: its commands and tasks self-register through
// linker sections, which the linker keeps only if the crate is
// referenced from here.
#[used]
static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

const BAUD: u32 = 115_200;

/// Actual CPU/peripheral clock: 144 MHz once the PLL is up, else the
/// board's measured boot clock.
pub(crate) static CPU_HZ: AtomicU32 = AtomicU32::new(board::PERIPH_HZ);

static mut UART: UsicUart = unsafe { UsicUart::new(board::CONSOLE.mmio.base) };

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
            CPU_HZ.load(Ordering::Relaxed),
            BAUD,
            board::CONSOLE_DX0_SOURCE,
        );
    }
    // TX pin last, so the line idles clean before the USIC drives it.
    gpio::Pin::from_ref(board::CONSOLE_TX).set_mode(gpio::Mode::Alt(board::CONSOLE_TX.af));
}

/// USIC0 service-request line 0: receive events (XMC4700 vector table).
const USIC0_SR0_IRQ: usize = 84;

fn usic_rx_irq() {
    // SAFETY: the ISR is the only reader of the RX side.
    while let Some(b) = unsafe { (*core::ptr::addr_of_mut!(UART)).read_byte() } {
        thyra_kernel::console::stdin_push(b);
    }
}

/// One-shot: measure the core clock against the 32.768 kHz hibernate
/// crystal (the only reference on this part that is independent of the
/// PLL). The RTC only ticks whole seconds, so this takes a couple of
/// them; `lscore` shows the measured figure once it lands.
static CPUCLK_CAL: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn cpuclk_calibrate() {
    match thyra_drivers::xmc4::cpuclk::calibrate() {
        Some(hz) => thyra_kernel::kprintln!(
            "cpuclk: measured {}.{:02} MHz against the 32.768 kHz crystal",
            hz / 1_000_000,
            (hz % 1_000_000) / 10_000
        ),
        None => thyra_kernel::kprintln!("cpuclk: no usable 32 kHz reference"),
    }
}

fn platform_tasks() {
    CPUCLK_CAL.spawn("cpuclk-cal", 1, cpuclk_calibrate).unwrap();
    // Storage bring-up is platform bring-up: register the board's
    // devices so `/dev`, `mount` and disk-loaded programs work in
    // every image, application or examples.
    devices::register();
    board::register_devices();
}

fn irq_init() {
    let hz = CPU_HZ.load(Ordering::Relaxed);
    ccu4::micros_init(hz); // microsecond timebase available from boot
    thyra_arch_armv7em::init_irqs_and_timer(hz);
    // SAFETY: console UART is initialized by now.
    unsafe {
        (*core::ptr::addr_of_mut!(UART)).enable_rx_fifo();
        (*core::ptr::addr_of_mut!(UART)).enable_rx_interrupt();
    }
    thyra_kernel::irq::register(USIC0_SR0_IRQ, usic_rx_irq);
}


#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

#[no_mangle]
extern "C" fn kmain() -> ! {
    // Vector table + CCU policy before anything else runs.
    thyra_arch_armv7em::init_cpu(0x0800_0000);
    let pll = clocks::init();
    if let Some(hz) = pll {
        CPU_HZ.store(hz, Ordering::Relaxed);
    }
    console_init();
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::kprintln!(
        "clocks: cpu {} MHz{}",
        CPU_HZ.load(Ordering::Relaxed) / 1_000_000,
        if pll.is_none() { " (PLL bring-up failed, boot clock)" } else { "" }
    );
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
        measure_cpu_hz: thyra_drivers::xmc4::cpuclk::measure_cpu_hz,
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
