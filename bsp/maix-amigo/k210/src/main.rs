//! ThyraOS on the Sipeed MAiX Amigo (Kendryte K210).
//!
//! The K210 implements machine and user modes only: there is no
//! supervisor mode, no MMU and no SBI. `arch/riscv64` is built with its
//! `m-mode` feature, which selects the machine CSRs in the boot, trap
//! and switch assembly.
//!
//! The boot ROM copies the image from SPI flash to `0x8000_0000` and
//! enters it with both harts running, so `boot.s` parks hart 1.
//! `kflash --sram` loads to the same address without touching flash,
//! which is how this board is iterated on.
//!
//! **Bring-up status: console only.** The kernel is not started yet.
//! What is proven here is the load path, the linker script, the M-mode
//! boot entry and the UARTHS driver. The timer, trap dispatch and
//! scheduler need the machine-mode paths in `arch/riscv64`, which are
//! written but not yet exercised on this part.

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::uarths::Uarths;

static UART: Uarths = unsafe { Uarths::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    UART.write_byte(b);
}

/// Entered from `boot.s` on hart 0, in machine mode, with .bss zeroed.
/// The boot ROM passes nothing useful, so both arguments are ignored.
#[no_mangle]
extern "C" fn kmain(_hartid: usize, _dtb: usize) -> ! {
    // The UARTHS divisor is derived from the CPU clock, not a fixed
    // peripheral clock. MaixPy reports 398.7 MHz on this part; the
    // board tree carries that as the console's clock-frequency, and
    // `lscore` will measure it once the timer is up.
    UART.init(board::CONSOLE.mmio.clock_hz, 115200);
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::kprintln!("K210: machine mode, hart 0, console on UARTHS");
    thyra_kernel::kprintln!("bring-up: console only, kernel not started");
    thyra_arch_riscv64::park()
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_riscv64::park()
}
