//! Hash-Crypt as a SHA-256 engine (UM11126 47.13, 47.14).
//!
//! The block hashes 512-bit blocks the CPU feeds it sixteen words at a
//! time through `INDATA` and its seven aliases (any of the eight
//! addresses takes the next word), pausing with `STATUS.WAITING` until
//! it wants the next block and raising `STATUS.DIGEST` when the last
//! one is in. The padding is the caller's (47.13.3); this driver does
//! it. `CTRL.MODE` 2 is SHA-256 and `NEW_HASH` starts a digest. The
//! word order is the SHA standard's, big-endian, which the engine
//! makes of the little-endian words it is given when `HASHSWPB` is
//! set (47.14.1); the digest words come out the same way and are
//! byte-swapped back into the standard's byte string.

use core::ptr::{read_volatile, write_volatile};

use super::syscon;

const HASH: usize = 0x400A_4000;
const CTRL: usize = HASH + 0x00;
const STATUS: usize = HASH + 0x04;
const INDATA: usize = HASH + 0x20;
const DIGEST0: usize = HASH + 0x40;

const CTRL_MODE_SHA256: u32 = 2;
const CTRL_NEW_HASH: u32 = 1 << 4;
const CTRL_HASHSWPB: u32 = 1 << 12;
const STATUS_WAITING: u32 = 1 << 0;
const STATUS_DIGEST: u32 = 1 << 1;
const STATUS_ERROR: u32 = 1 << 2;

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn wait(bit: u32) -> bool {
    for _ in 0..1_000_000u32 {
        let s = reg(STATUS);
        if s & STATUS_ERROR != 0 {
            return false;
        }
        if s & bit != 0 {
            return true;
        }
    }
    false
}

fn feed(block: &[u8; 64]) -> bool {
    if !wait(STATUS_WAITING) {
        return false;
    }
    for w in block.chunks(4) {
        set(INDATA, u32::from_be_bytes([w[0], w[1], w[2], w[3]]));
    }
    true
}

/// SHA-256 of `msg`, or `None` if the engine reports an error or
/// stops answering.
pub fn sha256(msg: &[u8]) -> Option<[u8; 32]> {
    syscon::enable(syscon::HASH);
    set(CTRL, CTRL_MODE_SHA256 | CTRL_NEW_HASH | CTRL_HASHSWPB);

    let mut block = [0u8; 64];
    let mut chunks = msg.chunks_exact(64);
    for c in &mut chunks {
        block.copy_from_slice(c);
        if !feed(&block) {
            return None;
        }
    }
    // Padding: 0x80, zeros, and the bit length big-endian in the last
    // eight bytes, spilling into a second block when the tail is 56
    // bytes or more.
    let tail = chunks.remainder();
    block = [0u8; 64];
    block[..tail.len()].copy_from_slice(tail);
    block[tail.len()] = 0x80;
    let bits = (msg.len() as u64) * 8;
    if tail.len() >= 56 {
        if !feed(&block) {
            return None;
        }
        block = [0u8; 64];
    }
    block[56..].copy_from_slice(&bits.to_be_bytes());
    if !feed(&block) {
        return None;
    }
    if !wait(STATUS_DIGEST) {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&reg(DIGEST0 + i * 4).to_be_bytes());
    }
    Some(out)
}
