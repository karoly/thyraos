//! ThyraOS on the ThyraOS SoC, a LiteX VexRiscv built for a Lattice
//! ECP5 (first board: the Muselab iCESugar Pro), on whichever board the
//! build selects (`bsp/<board>`, the crate's board feature).
//!
//! The SoC is gateware from `lattice/soc/icesugar_soc.py` beside this
//! repository. It has no BIOS and no boot ROM: the RV32IMAC core resets
//! in machine mode straight into the memory-mapped SPI flash, where
//! this image starts. `arch/riscv32`'s boot.s calls [`early.s`]'s
//! `_thyra_early` to bring the SDRAM up from the SRAM boot stack, then
//! copies the rest of the image into the SDRAM and enters [`kmain`]
//! there.
//!
//! Interrupts: the CLINT in the gateware is the timer and software
//! interrupt; the UART is line 0 on the core's LiteX controller.

#![no_std]
#![no_main]

mod gpu;
mod julia;

use board_current as board;
use thyra_arch_riscv32 as arch;
use thyra_drivers::litex_uart::LitexUart;
use thyra_kernel::BootInfo;

core::arch::global_asm!(
    include_str!("early.s"),
    dfii = const board::SDRAM_DFII.base,
);

// Pull thyra-platform in: its commands and tasks self-register through
// linker sections, which the linker keeps only if the crate is
// referenced.
#[used]
static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

static UART: LitexUart = unsafe { LitexUart::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    UART.write_byte(b);
}

/// Poll the UART at tick rate, used only if the board tree gives the
/// console no interrupt line.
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
    board::register_devices();
    if let Some(irq) = board::CONSOLE.mmio.irq {
        UART.enable_rx_interrupt();
        thyra_kernel::irq::register(arch::EXTERNAL_BASE + irq as usize, uart_rx_isr);
    } else {
        thyra_kernel::kprintln!("console: no interrupt line in the tree, falling back to polled receive");
        INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
    }
}

/// Drain the UART into the kernel's stdin, in interrupt context. The
/// rx event is a level that holds while the FIFO has a byte, so
/// draining is the whole acknowledgement.
fn uart_rx_isr() {
    while let Some(b) = UART.read_byte() {
        thyra_kernel::console::stdin_push(b);
    }
}

fn irq_init() {
    // The CLINT must be adopted first: with no SBI it is both the
    // timer and the software interrupt.
    arch::init_clint(board::CLINT.base);
    arch::init_irqs_and_timer(board::TIMEBASE_HZ);
}

/// mcycle counts core cycles while the CLINT's mtime counts the system
/// clock, so on this SoC the two agree by construction; measuring
/// still proves the timebase is what the tree says.
fn measure_cpu_hz() -> u32 {
    arch::measure_cpu_hz(board::TIMEBASE_HZ as u32)
}

/// Reset the whole SoC through the LiteX controller's ctrl_reset: the
/// core comes back up at the reset vector in flash, so this is a real
/// reboot into whatever image the flash holds.
fn reboot() -> ! {
    const CTRL_RESET: usize = 0x0;
    unsafe {
        core::ptr::write_volatile((board::CTRL.base + CTRL_RESET) as *mut u32, 1);
    }
    thyra_kernel::kprintln!("reboot: ctrl_reset did not take; halting instead");
    arch::park()
}

#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

/// Entered from boot.s in machine mode, running from SDRAM with .bss
/// zeroed. Nothing beneath us passes arguments, so both are 0.
#[no_mangle]
extern "C" fn kmain(_hartid: usize, _dtb: usize) -> ! {
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "riscv32",
        platform: board::BOARD,
        // No firmware hands a tree over: the board's own, compiled in.
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: arch::sync_code,
        idle: arch::wait_for_interrupt,
        park: arch::park,
        reboot,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: 0,
        irq_register: arch::irq_register,
        ipc_notify: None,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: arch::SCHED_API,
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    arch::park()
}
