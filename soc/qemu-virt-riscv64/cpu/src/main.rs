//! ThyraOS on QEMU `virt`, riscv64. Boots as an OpenSBI payload in S-mode.
//!
//! Run: `cargo xtask run riscv64`

#![no_std]
#![no_main]

use thyra_drivers::uart16550::Uart16550;
use thyra_kernel::BootInfo;

// Pull thyra-platform in: its commands and tasks self-register through
// linker sections, which the linker keeps only if the crate is
// referenced. This machine has no storage, so what it mounts at `/` is
// the read-only volume its tree declares and this build links in.
#[used]
static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

use board_current as board;

static UART: Uart16550 =
    unsafe { Uart16550::new(board::CONSOLE.mmio.base, board::CONSOLE.reg_shift as usize) };

fn putc(b: u8) {
    UART.write_byte(b);
}

fn irq_init() {
    thyra_arch_riscv64::init_irqs_and_timer(board::TIMEBASE_HZ);
}

// Which application provides the tasks (see [features] in Cargo.toml).
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

/// The `time` CSR runs at the platform timebase, independent of the
/// core clock, so cycles-per-tick gives the real frequency.
fn measure_cpu_hz() -> u32 {
    thyra_arch_riscv64::measure_cpu_hz(board::TIMEBASE_HZ as u32)
}

#[no_mangle]
extern "C" fn kmain(_hartid: usize, dtb: usize) -> ! {
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "riscv64",
        platform: board::BOARD,
        dtb,
        irq_init,
        sync_code: thyra_arch_riscv64::sync_code,
        idle: thyra_arch_riscv64::wait_for_interrupt,
        park: thyra_arch_riscv64::park,
        reboot: thyra_arch_riscv64::reboot,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: 0,
        irq_register: thyra_arch_riscv64::irq_register,
        ipc_notify: None,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_riscv64::SCHED_API,
    })
}

/// Drain the UART receive FIFO into the kernel's stdin. Runs in
/// interrupt context, so it does the least work that empties the
/// hardware: anything longer would hold off every other interrupt.
fn uart_rx_isr() {
    while let Some(b) = UART.read_byte() {
        thyra_kernel::console::stdin_push(b);
    }
}

/// Poll the UART at tick rate. Only used when the PLIC is unusable,
/// so that a console still exists to say why.
static INPUT_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        uart_rx_isr();
        thyra_kernel::sched::sleep(2);
    }
}

fn platform_tasks() {
    board::register_devices();
    // Interrupt-driven receive if the PLIC will have us, polling if
    // not. The fallback matters: a board whose firmware left the
    // controller undelegated would otherwise boot with a console that
    // prints but never listens, which looks like a hung kernel.
    if let (Some(irq), true) = (
        board::CONSOLE.mmio.irq,
        thyra_arch_riscv64::init_plic(board::PLIC.base, PLIC_CONTEXT_S_MODE),
    ) {
        UART.enable_rx_interrupt();
        thyra_kernel::irq::register(
            thyra_arch_riscv64::EXTERNAL_BASE + irq as usize,
            uart_rx_isr,
        );
    } else {
        thyra_kernel::kprintln!("console: falling back to polled receive");
        INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
    }
}

/// Context 1 is hart 0 in S-mode; context 0 is hart 0 in M-mode, which
/// belongs to OpenSBI. The pairing is per SoC, from its `plic` node's
/// `interrupts-extended`, not architectural.
const PLIC_CONTEXT_S_MODE: usize = 1;


#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_riscv64::park()
}
