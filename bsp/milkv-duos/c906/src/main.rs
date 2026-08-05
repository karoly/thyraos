//! ThyraOS on the Milk-V Duo S (SOPHGO SG2000, T-Head C906 @ 1 GHz).
//!
//! Chainloaded by U-Boot into supervisor mode with OpenSBI beneath, so
//! the riscv64 arch crate works unchanged: SBI provides the timer, the
//! console is a Synopsys 16550 whose divisor U-Boot already programmed.
//!
//! Run: `cargo xtask run duos` (builds an image to copy onto the SD card
//! — see bsp/milkv-duos/README.md for the U-Boot incantation).

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::uart16550::Uart16550;
use thyra_kernel::BootInfo;

static UART: Uart16550 =
    unsafe { Uart16550::new(board::CONSOLE.mmio.base, board::CONSOLE.reg_shift as usize) };

fn putc(b: u8) {
    UART.write_byte(b);
}

/// Poll UART RX into the kernel's stdin until the PLIC driver lands.
static INPUT_PUMP: thyra_kernel::task::Task<8192> = thyra_kernel::task::Task::new();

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

fn irq_init() {
    thyra_arch_riscv64::init_irqs_and_timer(board::TIMEBASE_HZ);
}

fn no_notify() {}

fn no_irq_register(_irq: usize, _handler: fn()) {}

#[cfg(feature = "application")]
use application::spawn_all;
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "application", feature = "examples")))]
compile_error!("build through `cargo xtask` (or enable the `application` feature)");

/// The `time` CSR runs at the platform timebase, independent of the
/// core clock, so cycles-per-tick gives the real frequency.
fn measure_cpu_hz() -> u32 {
    thyra_arch_riscv64::measure_cpu_hz(board::TIMEBASE_HZ as u32)
}

/// Chainloaded by U-Boot's `go`, which calls us as `entry(argc, argv)` —
/// *not* with OpenSBI's `(hartid, dtb)` pair that `boot.s` documents and
/// that QEMU's direct `-kernel` entry really does provide. So `a1` here
/// is an argument vector, not a device tree: report no DTB rather than a
/// pointer that looks plausible and would mislead the FDT parser when it
/// lands. Getting a real one means asking U-Boot for `fdtcontroladdr`.
#[no_mangle]
extern "C" fn kmain(_argc: usize, _argv: usize) -> ! {
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "riscv64",
        platform: "milkv-duos",
        dtb: 0,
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

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_riscv64::park()
}
