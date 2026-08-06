//! ThyraOS on the Milk-V Duo S (SOPHGO SG2000, T-Head C906 @ 1 GHz).
//!
//! Chainloaded by U-Boot into supervisor mode with OpenSBI beneath, so
//! the riscv64 arch crate works unchanged: SBI provides the timer, the
//! console is a Synopsys 16550 whose divisor U-Boot already programmed.
//!
//! Run: `cargo xtask run duos` (builds an image to copy onto the SD card
//! see bsp/milkv-duos/README.md for the U-Boot incantation).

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







/// Poll the UART at tick rate, used only when the PLIC is unusable.
static INPUT_PUMP: thyra_kernel::task::Task<8192> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        while let Some(b) = UART.read_byte() {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep(2);
    }
}

/// Context 1 is hart 0 in S-mode; context 0 is hart 0 in M-mode and
/// belongs to OpenSBI. From the SG2000 device tree's `plic` node.
const PLIC_CONTEXT_S_MODE: usize = 1;

fn platform_tasks() {
    // The C906 is a T-Head core, and a T-Head PLIC ignores S-mode
    // accesses until firmware sets a delegation bit that only M-mode
    // can write. `init_plic` tests for that rather than assuming it,
    // and this board keeps its polled fallback so a console still
    // exists to report the problem.
    // Both paths at once, on purpose.
    //
    // Every previous attempt to bring the PLIC up here replaced the
    // polled pump with interrupts, so when it failed the console went
    // silent and there was nothing left to ask. The console is the
    // thing under test; it cannot be the instrument as well.
    //
    // So: keep polling (the board stays usable no matter what), ALSO
    // arm the interrupt path, and count which one actually delivers
    // each byte. A reporter task prints both counters, so the answer
    // arrives whether or not interrupts work, and typing one character
    // is the whole experiment.
    INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
    // No PLIC probe on this board. Reading a single PLIC register from
    // S-mode does not fault and does not return: it stalls the core
    // dead, taking the console with it. Isolated by running the probe
    // as a task and varying only its priority: starved at priority 4
    // the board stayed healthy and served its shell; allowed to run at
    // priority 1 it died about six seconds after boot, which is the
    // sleep the probe waits out before its first access.
    //
    // The first access is a READ of the threshold register, so this is
    // not a dropped write. It matches the T-Head delegation gate: on a
    // C906 the PLIC ignores S-mode until firmware sets a bit at offset
    // 0x1F_FFFC that only M-mode can write, and Milk-V's OpenSBI
    // evidently does not. "Ignores" turns out to mean the bus
    // transaction never completes.
    //
    // So the interrupt path cannot be probed for on this SoC: probing
    // is itself fatal. It would need the firmware fixed, or a device
    // tree that tells us the PLIC is unusable before we touch it.
}

fn irq_init() {
    thyra_arch_riscv64::init_irqs_and_timer(board::TIMEBASE_HZ);
}

fn no_notify() {}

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

/// Chainloaded by U-Boot's `go`, which calls us as `entry(argc, argv)`,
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
        irq_register: thyra_arch_riscv64::irq_register,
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
