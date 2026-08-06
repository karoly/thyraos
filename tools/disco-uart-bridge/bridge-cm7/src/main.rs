//! STM32H745I-DISCO as a USB↔TTL serial adapter.
//!
//! Bridges USART3 (PB10/PB11, wired to the ST-LINK V3E virtual COM port)
//! to USART1 (PB6/PB7, the Arduino header D1/D0, per UM2488 Table 6), both
//! fixed at 460800 8N1,
//! the XpressReal T3 console rate. Runs on the Cortex-M7 straight off the
//! 64 MHz HSI reset clock; polled with the 8-deep hardware FIFOs, which at
//! 46 kB/s leaves the CPU ~99% idle.
//!
//! Deliberately dependency-free: no HAL, no PAC, no cortex-m-rt. The whole
//! machine model is this file plus link.ld.

#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};

// ---- Cortex-M vector table -------------------------------------------------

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

/// Top of DTCM (128 KiB at 0x2000_0000).
const STACK_TOP: usize = 0x2002_0000;

#[link_section = ".vector_table"]
#[used]
static VECTORS: [Vector; 16] = {
    let mut v = [Vector { handler: hang }; 16];
    v[0] = Vector { word: STACK_TOP };
    v[1] = Vector { handler: reset };
    v
};

unsafe extern "C" fn hang() -> ! {
    loop {}
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

// ---- Register map (STM32H745, RM0399) --------------------------------------

const RCC_AHB4ENR: usize = 0x5802_4400 + 0x0E0;
const RCC_APB1LENR: usize = 0x5802_4400 + 0x0E8;
const RCC_APB2ENR: usize = 0x5802_4400 + 0x0F0;
const AHB4ENR_GPIOB: u32 = 1 << 1;
const APB1LENR_USART3: u32 = 1 << 18;
const APB2ENR_USART1: u32 = 1 << 4;

const GPIOB: usize = 0x5802_0400;
const GPIO_MODER: usize = 0x00;
const GPIO_PUPDR: usize = 0x0C;
const GPIO_AFRL: usize = 0x20;

const USART3: usize = 0x4000_4800;
const USART1: usize = 0x4001_1000;
const U_CR1: usize = 0x00;
const U_BRR: usize = 0x0C;
const U_ISR: usize = 0x1C;
const U_ICR: usize = 0x20;
const U_RDR: usize = 0x24;
const U_TDR: usize = 0x28;

const CR1_UE: u32 = 1 << 0;
const CR1_RE: u32 = 1 << 2;
const CR1_TE: u32 = 1 << 3;
const CR1_FIFOEN: u32 = 1 << 29;
const ISR_RXFNE: u32 = 1 << 5;
const ISR_TXFNF: u32 = 1 << 7;
/// PE | FE | NE | ORE sticky error flags, cleared by writing ICR.
const ERR_FLAGS: u32 = 0b1111;

const HSI_HZ: u32 = 64_000_000;
const BAUD: u32 = 460_800;

// ---- Implementation --------------------------------------------------------

unsafe fn reg_set(addr: usize, bits: u32) {
    write_volatile(addr as *mut u32, read_volatile(addr as *const u32) | bits);
}

/// Put `pin` into alternate function `af`, with a pull-up so RX lines idle
/// high when nothing is wired.
unsafe fn gpio_af(base: usize, pin: u32, af: u32) {
    let moder = (base + GPIO_MODER) as *mut u32;
    let m = read_volatile(moder) & !(0b11 << (pin * 2)) | (0b10 << (pin * 2));
    write_volatile(moder, m);

    let pupdr = (base + GPIO_PUPDR) as *mut u32;
    let p = read_volatile(pupdr) & !(0b11 << (pin * 2)) | (0b01 << (pin * 2));
    write_volatile(pupdr, p);

    let afr = (base + GPIO_AFRL + 4 * (pin as usize / 8)) as *mut u32;
    let shift = (pin % 8) * 4;
    let a = read_volatile(afr) & !(0xf << shift) | (af << shift);
    write_volatile(afr, a);
}

unsafe fn uart_init(base: usize) {
    write_volatile((base + U_BRR) as *mut u32, (HSI_HZ + BAUD / 2) / BAUD);
    // FIFOEN may only change while UE is clear, hence two writes.
    write_volatile((base + U_CR1) as *mut u32, CR1_FIFOEN | CR1_TE | CR1_RE);
    reg_set(base + U_CR1, CR1_UE);
}

/// Move at most one byte from `src` to `dst`; never blocks, so the two
/// directions can't stall each other. Returns whether a byte moved.
unsafe fn pump(src: usize, dst: usize) -> bool {
    let isr = read_volatile((src + U_ISR) as *const u32);
    if isr & ERR_FLAGS != 0 {
        write_volatile((src + U_ICR) as *mut u32, ERR_FLAGS);
    }
    if isr & ISR_RXFNE != 0 && read_volatile((dst + U_ISR) as *const u32) & ISR_TXFNF != 0 {
        let b = read_volatile((src + U_RDR) as *const u32);
        write_volatile((dst + U_TDR) as *mut u32, b);
        return true;
    }
    false
}

unsafe fn send_str(base: usize, s: &str) {
    for b in s.bytes() {
        while read_volatile((base + U_ISR) as *const u32) & ISR_TXFNF == 0 {}
        write_volatile((base + U_TDR) as *mut u32, b as u32);
    }
}

#[no_mangle]
unsafe extern "C" fn reset() -> ! {
    reg_set(RCC_AHB4ENR, AHB4ENR_GPIOB);
    reg_set(RCC_APB1LENR, APB1LENR_USART3);
    reg_set(RCC_APB2ENR, APB2ENR_USART1);
    // Read back to guarantee the enables have taken effect before first use.
    let _ = read_volatile(RCC_APB2ENR as *const u32);

    gpio_af(GPIOB, 10, 7); // USART3_TX → ST-LINK VCP RX
    gpio_af(GPIOB, 11, 7); // USART3_RX ← ST-LINK VCP TX
    gpio_af(GPIOB, 6, 7); // USART1_TX → Arduino D1
    gpio_af(GPIOB, 7, 7); // USART1_RX ← Arduino D0

    uart_init(USART3);
    uart_init(USART1);

    // Beacon on the VCP until the first real byte moves in either
    // direction, so a silent bridge is distinguishable from a dead one.
    let mut beacon = true;
    let mut spins: u32 = 0;
    loop {
        if pump(USART3, USART1) | pump(USART1, USART3) {
            beacon = false;
        }
        if beacon {
            spins = spins.wrapping_add(1);
            // Each spin does ~6 slow APB reads; this lands around 2-4 s.
            if spins >= 1_000_000 {
                spins = 0;
                send_str(USART3, "disco-bridge alive, no traffic yet\r\n");
            }
        }
    }
}
