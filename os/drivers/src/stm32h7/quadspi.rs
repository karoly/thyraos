//! QUADSPI in indirect mode, just enough to talk to the DISCO's
//! soldered MT25TL01G NOR flash over one line: the "SPI against a real
//! device" proof. Command out on IO0, data back on IO1, exactly a plain
//! SPI bus; the quad/dual-flash modes stay untouched (dual-flash off
//! means bank 1's die answers alone, which is fine for identification).
//!
//! Kernel clock: rcc_hclk3 (the D1CCIPR reset mux) at 200 MHz, divided
//! to 25 MHz here.

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const QSPI: usize = 0x5200_5000;
const CR: usize = QSPI + 0x00;
const DCR: usize = QSPI + 0x04;
const SR: usize = QSPI + 0x08;
const FCR: usize = QSPI + 0x0C;
const DLR: usize = QSPI + 0x10;
const CCR: usize = QSPI + 0x14;
const DR: usize = QSPI + 0x20;

const CR_EN: u32 = 1 << 0;
const SR_TCF: u32 = 1 << 1;
const SR_BUSY: u32 = 1 << 5;

fn reg(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}

fn set(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

/// Send a one-line command and read `buf.len()` response bytes.
/// The caller routes CLK/NCS/IO0/IO1; returns false on timeout.
pub fn read_command(instruction: u8, buf: &mut [u8]) -> bool {
    rcc::enable(rcc::AHB3ENR, 14); // QSPIEN
    // /8 prescaler (25 MHz), enable. FSIZE covers any device (2^27 B);
    // identification never touches the address phase anyway.
    set(DCR, 26 << 16);
    set(CR, (7 << 24) | CR_EN);
    set(FCR, 0x1F); // clear stale flags
    set(DLR, buf.len() as u32 - 1);
    // Indirect read (FMODE=01), data on one line (DMODE=01), no
    // address, instruction on one line (IMODE=01). With no address
    // phase the transaction starts on this very write.
    set(CCR, (0b01 << 26) | (0b01 << 24) | (0b01 << 8) | instruction as u32);
    for b in buf.iter_mut() {
        let mut ok = false;
        for _ in 0..1_000_000 {
            // FLEVEL (SR[13:8]) counts bytes waiting in the FIFO.
            if (reg(SR) >> 8) & 0x3F != 0 {
                ok = true;
                break;
            }
        }
        if !ok {
            set(CR, 0);
            return false;
        }
        *b = unsafe { read_volatile(DR as *const u8) };
    }
    let mut done = false;
    for _ in 0..1_000_000 {
        if reg(SR) & SR_TCF != 0 || reg(SR) & SR_BUSY == 0 {
            done = true;
            break;
        }
    }
    set(FCR, 0x1F);
    set(CR, 0);
    done
}
