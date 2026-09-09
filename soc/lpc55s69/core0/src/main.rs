//! ThyraOS on the NXP LPC55S69's Cortex-M33 core 0, on whichever
//! board the build selects (`bsp/<board>`, the crate's board feature).
//!
//! Console: a Flexcomm USART on the board's `CONSOLE` pins at 115200
//! 8N1, clocked from the 12 MHz FRO so it is right whatever the core
//! runs on. The core itself comes off the boot ROM's 48 MHz
//! and goes to 96 MHz on FRO_HF, or to 150 MHz on PLL0 from the 16 MHz
//! crystal on revision 1B silicon, and then measures what it got
//! against that crystal with the frequency meter, so the tick and
//! `lscore` rest on a measurement rather than on a selector.
//!
//! Run: `cargo xtask run lpc` (flashes via probe-rs over the on-board
//! LPC-Link2, which speaks CMSIS-DAP).

#![no_std]
#![no_main]

mod devices;
mod peer;

use core::sync::atomic::{AtomicU32, Ordering};

use board_current as board;
use thyra_drivers::lpc55::{ctimer, freqme, iocon, syscon, usart::Usart};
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

/// The console's Flexcomm index, from the board's console node.
const CONSOLE_FLEXCOMM: usize = syscon::flexcomm_index(board::CONSOLE.mmio.base);

fn console_init() {
    syscon::enable(syscon::flexcomm(CONSOLE_FLEXCOMM));
    syscon::flexcomm_clock(CONSOLE_FLEXCOMM, syscon::FlexcommClock::Fro12M);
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
    board::devices::register();
    // The shared area first, so the pump never reads whatever the ring's
    // RAM held before; then the pump; then core 1 is released into it.
    peer::shared_init(CPU_HZ.load(Ordering::Relaxed));
    peer::LOG_PUMP.spawn("log-pump", 3, peer::log_pump).unwrap();
    peer::start();
}

/// The core clock as the frequency meter sees it against the crystal:
/// the main clock through the AHB divider. Zero until the crystal runs.
fn measure_cpu_hz() -> u32 {
    let tree = syscon::ClockTree::read(board::XTAL_HZ);
    if !tree.crystal_ready {
        return 0;
    }
    freqme::measure(freqme::Source::Main, freqme::Source::Crystal, board::XTAL_HZ, 16)
        .map(|hz| hz / (tree.ahb_div + 1))
        .unwrap_or(0)
}

/// Take the core from the ROM's 48 MHz to what the silicon allows,
/// and store what the selectors then say. Revision 1B runs to 150 MHz
/// on PLL0 from the crystal; revision 0A stops at 100 MHz, so it gets
/// FRO_HF's 96 MHz (UM11126 4.4.1). Any failure leaves the core where
/// it was, which is still a working clock.
fn clocks_up() {
    let rev = syscon::chip_revision();
    let crystal = syscon::crystal_start();
    let target = if rev >= 1 && crystal {
        // 16 MHz times 150 over (8 times 2 times 1): NXP's own 150 MHz
        // setting for this board, Fcco 300 MHz.
        syscon::run_on_pll0(board::XTAL_HZ, 8, 150, 1)
    } else {
        None
    };
    if target.is_none() {
        syscon::run_on_fro_hf_96();
    }
    let tree = syscon::ClockTree::read(board::XTAL_HZ);
    match tree.cpu_hz() {
        Some(hz) => CPU_HZ.store(hz, Ordering::Relaxed),
        None => {}
    }
    let measured = measure_cpu_hz();
    thyra_kernel::kprintln!(
        "clocks: revision {}, cpu {} MHz from the selectors (MAINCLKSELA {}, MAINCLKSELB {}, AHBCLKDIV {}, FLASHTIM {}), measured {}.{:03} MHz against the {} MHz crystal{}",
        if rev == 0 { "0A" } else if rev == 1 { "1B" } else { "?" },
        CPU_HZ.load(Ordering::Relaxed) / 1_000_000,
        tree.sel_a,
        tree.sel_b,
        tree.ahb_div,
        tree.flashtim,
        measured / 1_000_000,
        (measured % 1_000_000) / 1_000,
        board::XTAL_HZ / 1_000_000,
        if crystal { "" } else { " (crystal not ready)" }
    );
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(CPU_HZ.load(Ordering::Relaxed));
    // SAFETY: console UART is initialized by now.
    unsafe { (*core::ptr::addr_of_mut!(UART)).enable_rx_interrupt() };
    thyra_kernel::irq::register(board::CONSOLE_IRQ as usize, usart_rx_irq);
    thyra_kernel::irq::register(peer::MAILBOX_IRQ, peer::doorbell_irq);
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
    // rather than assumed, and then raised: the tick is armed from
    // what the selectors say afterwards.
    let (hz, (a, b, div)) = syscon::main_clock_hz(board::XTAL_HZ);
    thyra_kernel::kprintln!(
        "clocks: boot ROM left cpu at {} MHz (MAINCLKSELA {a}, MAINCLKSELB {b}, AHBCLKDIV {div})",
        hz.unwrap_or(0) / 1_000_000
    );
    clocks_up();
    // The microsecond timebase, from the main clock now that it is
    // known; the divider is exact for a whole number of megahertz.
    let tick = ctimer::micros_init(CPU_HZ.load(Ordering::Relaxed));
    if tick != 1_000_000 {
        thyra_kernel::kprintln!("timer0: tick is {tick} Hz, not 1 MHz");
    }
    thyra_kernel::main(&BootInfo {
        arch: "armv8m",
        platform: board::BOARD,
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        idle: thyra_arch_armv7em::wait_for_interrupt,
        park: thyra_arch_armv7em::park,
        reboot: thyra_arch_armv7em::reboot,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: peer::SHARED_IPC,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: Some(peer::ring_core1),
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
