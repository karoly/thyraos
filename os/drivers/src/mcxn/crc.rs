//! The CRC engine, `CRC0` at 0x400C_B000 (header).
//!
//! This is the Kinetis engine, not the LPC one: a data register, a
//! polynomial register, and a control word (`CTRL`, +0x08) whose
//! fields are `TCRC` (bit 24, 32-bit checksum), `WAS` (bit 25, the
//! next data write is the seed), `FXOR` (bit 26, complement the
//! result), `TOTR` (bits 29:28, transpose the result) and `TOT` (bits
//! 31:30, transpose the data), transpose codes 0 none, 1 bits within
//! bytes, 2 bits and bytes, 3 bytes only (NXP's `fsl_crc.h`). NXP's
//! `CRC_Init` writes the control word, the polynomial, the control
//! word with `WAS`, the seed through `DATA`, then the control word
//! again; data follows as byte or word writes to `DATA` (AN14271).
//!
//! CRC-32 (the reflected IEEE one) is polynomial 0x04C11DB7, seed
//! 0xFFFFFFFF, both transposes bits-and-bytes, complemented.
//! CRC-32/MPEG-2, the cross-board vector's flavour, is the same
//! polynomial and seed with no transpose and no complement, the data
//! fed high byte first.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const CRC: usize = 0x400C_B000;
const DATA: usize = CRC + 0x00;
const GPOLY: usize = CRC + 0x04;
const CTRL: usize = CRC + 0x08;

const CTRL_TCRC32: u32 = 1 << 24;
const CTRL_WAS: u32 = 1 << 25;
const CTRL_FXOR: u32 = 1 << 26;
const CTRL_TOTR_SHIFT: u32 = 28;
const CTRL_TOT_SHIFT: u32 = 30;
const TRANSPOSE_BITS_AND_BYTES: u32 = 2;

const POLY_CRC32: u32 = 0x04C1_1DB7;

pub struct Crc;

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

impl Crc {
    pub fn new() -> Crc {
        syscon::enable(syscon::CRC);
        Crc
    }

    fn start(&mut self, ctrl: u32, seed: u32) {
        set(CTRL, ctrl);
        set(GPOLY, POLY_CRC32);
        set(CTRL, ctrl | CTRL_WAS);
        set(DATA, seed);
        set(CTRL, ctrl);
    }

    /// CRC-32 of `bytes`, the reflected IEEE flavour every tool calls
    /// CRC-32.
    pub fn crc32_bytes(&mut self, bytes: &[u8]) -> u32 {
        let ctrl = CTRL_TCRC32
            | CTRL_FXOR
            | (TRANSPOSE_BITS_AND_BYTES << CTRL_TOT_SHIFT)
            | (TRANSPOSE_BITS_AND_BYTES << CTRL_TOTR_SHIFT);
        self.start(ctrl, 0xFFFF_FFFF);
        for &b in bytes {
            unsafe { write_volatile(DATA as *mut u8, b) };
        }
        reg(DATA)
    }

    /// CRC-32/MPEG-2 of `words`, each fed high byte first: the
    /// cross-board vector's arithmetic.
    pub fn crc32_mpeg2(&mut self, words: &[u32]) -> u32 {
        self.start(CTRL_TCRC32, 0xFFFF_FFFF);
        for &w in words {
            for b in w.to_be_bytes() {
                unsafe { write_volatile(DATA as *mut u8, b) };
            }
        }
        reg(DATA)
    }
}

impl Default for Crc {
    fn default() -> Self {
        Self::new()
    }
}
