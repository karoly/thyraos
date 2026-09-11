//! ThyraOS on the Kendryte K210, on whichever board the build selects
//! (`bsp/<board>`, the crate's board feature).
//!
//! The K210 implements machine and user modes only: there is no
//! supervisor mode, no MMU and no SBI. `arch/riscv64` is built with its
//! `m-mode` feature, which selects the machine CSRs in the boot, trap
//! and switch assembly, and the CLINT handed over in `irq_init` stands
//! in for SBI as the timer and software-interrupt source.
//!
//! The boot ROM copies the image from SPI flash to `0x8000_0000` and
//! enters it with both harts running, so `boot.s` parks hart 1.
//! `kflash --sram` loads to the same address without touching flash,
//! which is how this board is iterated on: `cargo xtask run maix`.

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::uarths::Uarths;
use thyra_kernel::BootInfo;

// Pull thyra-platform in: its commands and tasks self-register through
// linker sections, which the linker keeps only if the crate is
// referenced. This kernel drives no storage, so what it mounts at `/`
// is the read-only volume its tree declares and this build links in.
#[used]
static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

static UART: Uarths = unsafe { Uarths::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    UART.write_byte(b);
}

/// Poll the UART at tick rate, used only if the PLIC refuses
/// configuration and the console cannot interrupt.
static INPUT_PUMP: thyra_kernel::task::Task<8192> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        while let Some(b) = UART.read_byte() {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep(2);
    }
}

/// Context 0 is hart 0 in M-mode: the K210's PLIC lists its contexts
/// in the usual (hart, privilege) order, per `k210.dtsi`'s
/// `interrupts-extended`. There is no S-mode on this part to collide
/// with.
const PLIC_CONTEXT_M_MODE: usize = 0;

fn platform_tasks() {
    board::register_devices();
    if let (Some(irq), true) = (
        board::CONSOLE.mmio.irq,
        thyra_arch_riscv64::init_plic(board::PLIC.base, PLIC_CONTEXT_M_MODE),
    ) {
        UART.enable_rx_interrupt();
        thyra_kernel::irq::register(
            thyra_arch_riscv64::EXTERNAL_BASE + irq as usize,
            uart_rx_isr,
        );
    } else {
        thyra_kernel::kprintln!("console: no usable PLIC, falling back to polled receive");
        INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
    }
}

/// Drain the UARTHS into the kernel's stdin, in interrupt context. The
/// receive-watermark condition deasserts once the FIFO is empty, so
/// draining is the whole acknowledgement.
fn uart_rx_isr() {
    while let Some(b) = UART.read_byte() {
        thyra_kernel::console::stdin_push(b);
    }
}

fn irq_init() {
    // The CLINT must be adopted first: with no SBI it is both the
    // timer and the software interrupt.
    thyra_arch_riscv64::init_clint(board::CLINT.base);
    thyra_arch_riscv64::init_irqs_and_timer(board::TIMEBASE_HZ);
}


/// `rdcycle` counts core cycles while the CLINT's mtime ticks at a
/// fixed 7.8 MHz, so their ratio is the real core clock; the board
/// tree's 400 MHz is only the boot ROM's setting.
fn measure_cpu_hz() -> u32 {
    thyra_arch_riscv64::measure_cpu_hz(board::TIMEBASE_HZ as u32)
}

/// Reset through sysctl's soft-reset register. ThyraOS lives only in
/// SRAM, so this lands in whatever the SPI flash holds (stock MaixPy).
fn reboot() -> ! {
    /// K210_SYSCTL_SOFT_RESET in Linux's `soc/canaan/k210-sysctl.h`.
    const SOFT_RESET: usize = 0x30;
    unsafe {
        core::ptr::write_volatile((board::SYSCTL.base + SOFT_RESET) as *mut u32, 1);
    }
    thyra_kernel::kprintln!("reboot: sysctl soft reset did not take; halting instead");
    thyra_arch_riscv64::park()
}

#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

/// Entered from `boot.s` on hart 0, in machine mode, with .bss zeroed.
/// The boot ROM passes nothing useful, so both arguments are ignored.
#[no_mangle]
extern "C" fn kmain(_hartid: usize, _dtb: usize) -> ! {
    // The UARTHS divisor is derived from the CPU clock, not a fixed
    // peripheral clock. The board tree carries the boot ROM's setting
    // as the console's clock-frequency; `lscore` shows the measured
    // truth once the timer is up.
    UART.init(board::CONSOLE.mmio.clock_hz, 115200);
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "riscv64",
        platform: board::BOARD,
        dtb: 0,
        irq_init,
        sync_code: thyra_arch_riscv64::sync_code,
        idle: thyra_arch_riscv64::wait_for_interrupt,
        park: thyra_arch_riscv64::park,
        reboot,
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

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_riscv64::park()
}
