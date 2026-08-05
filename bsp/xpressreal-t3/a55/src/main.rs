//! ThyraOS on the XpressReal T3 — Realtek RTD1619B, 4× Cortex-A55.
//!
//! Chainloaded by the board's U-Boot 2024.01, which hands off at EL2:
//! `loady 0x10000000`, `dcache flush`, `icache off`, `go`. UART0 is
//! U-Boot's own console (460800 8N1) and is left configured.
//!
//! Run: `cargo xtask run t3 [--example NAME]`.

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::uart16550::Uart16550;
use thyra_kernel::BootInfo;

/// UART0, Synopsys DW 16550 with 32-bit register spacing.
static UART: Uart16550 =
    unsafe { Uart16550::new(board::CONSOLE.mmio.base, board::CONSOLE.reg_shift as usize) };

fn putc(b: u8) {
    UART.write_byte(b);
}

fn irq_init() {
    thyra_arch_aarch64::init_irqs_and_timer_gicv3(board::GICD.base, board::GICR.base);
}

static INPUT_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        while let Some(b) = UART.read_byte() {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep(2);
    }
}

// ---- SMP bring-up (roadmap M7, first slice) --------------------------------
// The A55s are started through PSCI (`enable-method = "psci"`,
// `method = "smc"` in the vendor tree; MPIDRs 0x0/0x100/0x200/0x300, so
// core N is affinity level 1). A started core replays the primary's MMU
// on its own stack, wakes its GIC redistributor and reports itself
// online; it parks there until the scheduler learns to place work on it.

/// MPIDR of core `n` on this SoC (verified against rtd16xx.dtsi).
fn mpidr_of(core: u64) -> u64 {
    core << 8
}

thyra_kernel::command!("core", "core [start N|status]: secondary A55 bring-up", |args| {
    let mut w = args.split_whitespace();
    match (w.next(), w.next()) {
        (None, _) | (Some("status"), _) => {
            let mask = thyra_arch_aarch64::online_mask();
            thyra_kernel::kprintln!("  core  state");
            for n in 0..board::CPUS.len() {
                thyra_kernel::kprintln!(
                    "  {:<5} {}",
                    board::CPUS[n].name,
                    if n == 0 {
                        "running ThyraOS (primary)"
                    } else if mask & (1 << n) != 0 {
                        "online, parked (no scheduler yet)"
                    } else {
                        "held by firmware"
                    }
                );
            }
        }
        (Some("start"), Some(n)) => {
            let Ok(n) = n.parse::<u64>() else {
                return thyra_kernel::kprintln!("usage: core start <1..3>");
            };
            if n == 0 || n as usize >= board::CPUS.len() {
                return thyra_kernel::kprintln!("core {n}: not a secondary on this SoC");
            }
            match thyra_arch_aarch64::psci_cpu_on(mpidr_of(n), n) {
                0 => {
                    thyra_kernel::sched::sleep_ms(50);
                    let mask = thyra_arch_aarch64::online_mask();
                    if mask & (1 << n) != 0 {
                        thyra_kernel::kprintln!("core {n}: PSCI ON, reported online");
                    } else {
                        thyra_kernel::kprintln!(
                            "core {n}: PSCI accepted but the core has not reported in"
                        );
                    }
                }
                -4 => thyra_kernel::kprintln!("core {n}: already on"),
                e => thyra_kernel::kprintln!("core {n}: PSCI refused ({e})"),
            }
        }
        _ => thyra_kernel::kprintln!("usage: core [start <1..3>|status]"),
    }
});

fn platform_tasks() {
    // SAFETY: once, before any LED or button is bound.
    unsafe { thyra_drivers::rtd16xx::board_devices::init(board::GPIO.base) };
    INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
}

fn no_notify() {}

fn no_irq_register(_irq: usize, _handler: fn()) {}

#[cfg(feature = "application")]
use application::spawn_all;
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "application", feature = "examples")))]
compile_error!("build through `cargo xtask` (or enable the `application` feature)");

/// `go` calls the image as `entry(argc, argv)`, so there is no device
/// tree to inherit; `dtb` is reported as 0.
#[no_mangle]
extern "C" fn kmain(_argc: usize, _argv: usize) -> ! {
    // DRAM bank 0 is 0x0004_0000..0x7fff_ffff; map the low 2 GiB Normal
    // so LDXR/STXR work, the rest Device. Must precede any atomic.
    thyra_arch_aarch64::init_mmu(0, 0x8000_0000);
    thyra_arch_aarch64::init_cpu();
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "aarch64",
        platform: "xpressreal-t3",
        dtb: 0,
        irq_init,
        sync_code: thyra_arch_aarch64::sync_code,
        idle: thyra_arch_aarch64::wait_for_interrupt,
        park: thyra_arch_aarch64::park,
        reboot: thyra_arch_aarch64::reboot,
        preemptive: true,
        measure_cpu_hz: thyra_arch_aarch64::measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: 0,
        irq_register: no_irq_register,
        ipc_notify: no_notify,
        app_tasks: spawn_all,
        platform_tasks,
        sched_api: thyra_arch_aarch64::SCHED_API,
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_aarch64::park()
}
