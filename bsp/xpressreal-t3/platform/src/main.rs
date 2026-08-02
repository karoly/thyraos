//! ThyraOS on the XpressReal T3 — Realtek RTD1619B, 4× Cortex-A55.
//!
//! Chainloaded by the board's U-Boot 2024.01: `loady 0x10000000` then
//! `go`. The bootloader leaves UART0 configured as its own console
//! (460800 8N1), so we inherit a working serial line.
//!
//! **Stage 1 — console only.** The RTD1619B has a GIC**v3**, which
//! `drivers/gicv2.rs` cannot drive: v3 moves the CPU interface into
//! system registers and gates each core behind a redistributor. Until
//! `drivers/gicv3.rs` lands, `irq_init` leaves interrupts masked, so the
//! banner prints and the board idles — no timer tick, so no preemption
//! and no spawned task runs. That is expected, and it isolates "is the
//! chainload and console right?" from "is the interrupt controller
//! right?" — the two questions that were tangled together on the Pico-Pi.
//!
//! Run: `cargo xtask run t3` (once xtask learns this target).

#![no_std]
#![no_main]

use board_xpressreal_t3 as board;
use thyra_drivers::uart16550::Uart16550;
use thyra_kernel::BootInfo;

/// UART0 at `0x9800_7800`, 32-bit register spacing. Verified on the board
/// from U-Boot: `md 0x98007800` reads back LCR=0x03 (8N1) and IIR=0xc1
/// (FIFO enabled), which is a live, configured 16550.
static UART: Uart16550 =
    unsafe { Uart16550::new(board::CONSOLE.mmio.base, board::CONSOLE.reg_shift as usize) };

fn putc(b: u8) {
    UART.write_byte(b);
}

/// The RTD1619B has a GICv3: distributor in MMIO, CPU interface in
/// `ICC_*_EL1`, and this core's private interrupts (including the timer
/// PPI) behind its own redistributor frame.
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

fn platform_tasks() {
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

/// `go` calls us as `entry(argc, argv)`, not with a device-tree pointer —
/// the same contract that caught us on the Pico-Pi and the Duo S. Report
/// no DTB rather than a plausible-looking junk pointer.
#[no_mangle]
extern "C" fn kmain(_argc: usize, _argv: usize) -> ! {
    // Vectors first: without a GICv3 driver `irq_init` does nothing, and
    // the vectors used to be installed in there — leaving faults with
    // nowhere to go and turning any bug into a silent hang.
    // U-Boot hands off at EL2; boot.s drops to EL1, which leaves EL1
    // with no translation regime — so build ours before any atomic runs.
    // bdinfo reports DRAM bank 0 as 0x0004_0000..0x7fff_ffff.
    thyra_arch_aarch64::init_mmu(0, 0x8000_0000);
    thyra_arch_aarch64::init_cpu();
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "aarch64",
        platform: "xpressreal-t3",
        dtb: 0,
        irq_init,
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
