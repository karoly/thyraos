//! ThyraOS on QEMU `virt`, riscv64. Boots as an OpenSBI payload in S-mode.
//!
//! Run: `cargo xtask run riscv64`

#![no_std]
#![no_main]

use thyra_drivers::uart16550::Uart16550;
use thyra_kernel::BootInfo;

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
#[cfg(feature = "application")]
use application::spawn_all;
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "application", feature = "examples")))]
compile_error!("build through `cargo xtask` (or enable the `app` feature)");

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
        platform: "qemu-virt",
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
        irq_register: no_irq_register,
        ipc_notify: no_notify,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_riscv64::SCHED_API,
    })
}

// Poll the UART RX into the kernel's stdin at tick rate, because QEMU virt
// keyboard input without needing GIC/PLIC wiring yet.
static INPUT_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        while let Some(b) = UART.read_byte() {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep(2);
    }
}

fn platform_tasks() {
    INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
}

fn no_notify() {}

fn no_irq_register(_irq: usize, _handler: fn()) {}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_riscv64::park()
}
