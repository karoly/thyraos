//! Cortex-M4 parking stub for the STM32H745's second core.
//!
//! The factory demo in flash bank 2 would otherwise keep running and poke
//! at GPIOJ (shared with the LCD), fighting the CM7 UART bridge. The CM4
//! auto-boots by option-byte default, so give it this instead: sleep forever.

#![no_std]
#![no_main]

union Vector {
    handler: unsafe extern "C" fn() -> !,
    word: usize,
}
unsafe impl Sync for Vector {}

impl Copy for Vector {}
impl Clone for Vector {
    fn clone(&self) -> Self {
        *self
    }
}

/// Top of SRAM1 (D2 domain); only ever touched if a fault fires.
const STACK_TOP: usize = 0x1002_0000;

#[link_section = ".vector_table"]
#[used]
static VECTORS: [Vector; 16] = {
    let mut v = [Vector { handler: reset }; 16];
    v[0] = Vector { word: STACK_TOP };
    v
};

#[no_mangle]
unsafe extern "C" fn reset() -> ! {
    loop {
        core::arch::asm!("wfi");
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
