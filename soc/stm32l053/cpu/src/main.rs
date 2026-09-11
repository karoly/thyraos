//! ThyraOS on the STM32L053R8, the Cortex-M0+ on a NUCLEO-L053R8 with
//! the STEVAL-FKI433V2 radio board on its headers.
//!
//! This is the smallest machine in the tree by a wide margin: 8 KiB of
//! RAM and 64 KiB of flash, against a board like the MCXN947's 1 MiB
//! and 176 KiB. Two consequences run through the whole image.
//!
//! **The kernel is built `tiny`.** Its static floor (thread table,
//! timer service stack, console buffer) is 8.4 kB at the usual sizes,
//! which does not fit in 8 KiB at all, never mind leaving room for a
//! task. The feature scales those four statics; nothing else changes.
//!
//! **There is no shell and no example.** The interactive shell wants
//! about 40 kB of RAM, most of it one task stack. What this image runs
//! is one task, which is what a radio node is: the console is here to
//! report, not to be typed at.
//!
//! Run: `cargo xtask run l053`

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::stm32_usart::Stm32Usart;
use thyra_drivers::stm32l0::{clocks, gpio, rcc};
use thyra_hal::OutputPin;
use thyra_kernel::BootInfo;

static UART: Stm32Usart = unsafe { Stm32Usart::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    UART.write_byte(b);
}

fn irq_init() {
    thyra_arch_armv6m::init_irqs_and_timer(clocks::CORE_HZ);
}

/// The core clock, which this image sets and therefore knows. The part
/// has no cycle counter to measure it with, so the honest answer is the
/// one the clock tree was left at.
fn measure_cpu_hz() -> u32 {
    clocks::CORE_HZ
}

/// Route the console pins to USART2 and turn the peripheral on.
///
/// The pins carry their alternate function in the tree
/// (`PA2.4`/`PA3.4`), so nothing here names a number the board did not
/// state.
fn console_up(hz: u32) {
    rcc::enable(rcc::APB1ENR, rcc::USART2EN);
    gpio::Pin::from_ref(board::CONSOLE_TX).into_alternate(board::CONSOLE_TX.af);
    gpio::Pin::from_ref(board::CONSOLE_RX).into_alternate(board::CONSOLE_RX.af);
    // No FIFO on this part: CR1 bit 29 is reserved here and FIFOEN on
    // the H7 the driver was written for.
    UART.init_without_fifo(hz, 115200);
}

#[no_mangle]
extern "C" fn kmain() -> ! {
    // Before anything else: the vector table is at the base of flash,
    // where this image is linked.
    thyra_arch_armv6m::init_cpu(0x0800_0000);
    let hz = clocks::init();
    console_up(hz);
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::kprintln!(
        "clocks: cpu {} MHz (HSI16, no PLL), console USART2 at 115200",
        hz / 1_000_000
    );
    thyra_kernel::main(&BootInfo {
        arch: "armv6m",
        platform: board::BOARD,
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv6m::sync_code,
        idle: thyra_arch_armv6m::wait_for_interrupt,
        park: thyra_arch_armv6m::park,
        reboot: thyra_arch_armv6m::reboot,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: 0,
        irq_register: thyra_arch_armv6m::irq_register,
        ipc_notify: None,
        app_tasks: spawn_app,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv6m::SCHED_API,
    })
}

/// Drain the receive register into the kernel's stdin. Runs in
/// interrupt context, so it does the least work that empties the
/// hardware.
fn uart_rx_isr() {
    while let Some(b) = UART.read_byte() {
        thyra_kernel::console::stdin_push(b);
    }
}

fn platform_tasks() {
    board::register_devices();
    if let Some(irq) = board::CONSOLE.mmio.irq {
        UART.enable_rx_interrupt();
        thyra_kernel::irq::register(irq as usize, uart_rx_isr);
    }
}

/// Bring the radio up and ask it who it is.
///
/// This is the whole point of the board, and the first thing worth
/// asking: the part number comes back only if the bus, the chip select,
/// the clock polarity and the shutdown pin are all right, so one line
/// of output settles the wiring.
fn radio_up() {
    use thyra_drivers::s2lp::{S2lp, PARTNUM, VERSION};
    use thyra_drivers::stm32l0::spi::{Div, Mode, Spi};

    rcc::enable(rcc::APB2ENR, rcc::SPI1EN);
    gpio::Pin::from_ref(board::RADIO_MOSI).into_alternate(board::RADIO_MOSI.af);
    gpio::Pin::from_ref(board::RADIO_MISO).into_alternate(board::RADIO_MISO.af);
    gpio::Pin::from_ref(board::RADIO_SCK).into_alternate(board::RADIO_SCK.af);
    // The EEPROM shares this bus. Hold it deselected rather than trust
    // its pull-up, which is the difference between "idle" and "cannot
    // answer".
    let mut eeprom_cs = gpio::Pin::from_ref(board::EEPROM_CS).into_output();
    eeprom_cs.set_high();

    // SAFETY: SPI1's clock is on and nothing else drives this block.
    let spi = unsafe { Spi::new(board::RADIO_SPI.base) };
    // 2 MHz, well inside the part's 10 MHz ceiling and gentle on a
    // stack of headers.
    spi.init(Mode::Mode0, Div::By8);

    let cs = gpio::Pin::from_ref(board::RADIO_CS).into_output();
    let sdn = gpio::Pin::from_ref(board::RADIO_SDN).into_output();
    let mut radio = S2lp::new(spi, cs, sdn);
    radio.power_up(thyra_kernel::sched::sleep);

    let (partnum, version) = radio.device_info();
    if (partnum, version) == (PARTNUM, VERSION) {
        thyra_kernel::kprintln!("radio: S2-LP present, part {partnum:#04x} version {version:#04x}");
    } else {
        thyra_kernel::kprintln!(
            "radio: no S2-LP (read part {partnum:#04x} version {version:#04x}, expected {PARTNUM:#04x}/{VERSION:#04x})"
        );
    }
}

/// The one application task, and the whole demonstration for now: the
/// board's LED says the scheduler is running, and the console says the
/// clock is.
///
/// Two kilobytes of the eight, which is a lot to spend and was measured
/// rather than chosen. `core::fmt` is deep on this architecture, and
/// this part has no MPU: at 512 bytes the task corrupted memory below
/// its stack and wandered off mid-print, with nothing to say so. The
/// minute line reports the high-water mark, because on a board with no
/// stack guards and no `stacks` command that number is the only warning
/// anyone gets.
static BLINK: thyra_kernel::task::Task<2048> = thyra_kernel::task::Task::new();

/// The kernel's tick rate, for turning ticks into seconds.
const TICK_HZ: u32 = thyra_kernel::timer::TICK_HZ as u32;

fn blink() {
    radio_up();
    let mut led = board::take_led(0);
    // Ticks, not milliseconds: half a second is fifty of them at the
    // kernel's 100 Hz.
    const HALF_SECOND: u32 = TICK_HZ / 2;
    let mut halves: u32 = 0;
    loop {
        if let Some(l) = led.as_mut() {
            l.toggle();
        }
        thyra_kernel::sched::sleep(HALF_SECOND);
        halves = halves.wrapping_add(1);
        // Once a minute, not once a second: this console is a report,
        // and a line every second is noise on a node that should idle.
        if halves % (2 * 60) == 0 {
            let stack = thyra_kernel::sched::stack_usage(thyra_kernel::sched::current());
            let (used, total) = stack.unwrap_or((0, 0));
            thyra_kernel::kprintln!(
                "up {} s, blink stack {used}/{total} bytes",
                thyra_kernel::timer::ticks() / TICK_HZ
            );
        }
    }
}

fn spawn_app(_core: thyra_kernel::task::CoreId, _cluster: thyra_kernel::task::ClusterId) {
    if BLINK.spawn("blink", 2, blink).is_err() {
        thyra_kernel::kprintln!("blink: no thread slot");
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_armv6m::park()
}
