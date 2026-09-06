//! RTT console backend: a control block in RAM that a debug probe
//! finds by scanning for its magic string, then reads and writes over
//! SWD behind the running CPU's back. Vendor-neutral by construction;
//! any target a probe can memory-scan can host it. This is the whole
//! console on boards whose debug header carries no UART (Thingy:53).
//!
//! One up buffer (target to host, the kernel log) and one down buffer
//! (host to target, shell keystrokes). The up buffer drops bytes when
//! the host is not draining: the console must never block the kernel.

use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

#[repr(C)]
struct RttBuffer {
    name: *const u8,
    buf: *mut u8,
    size: u32,
    /// Written by the producer (us for up, the probe for down).
    wr: u32,
    /// Written by the consumer (the probe for up, us for down).
    rd: u32,
    flags: u32,
}

#[repr(C)]
struct RttControl {
    id: [u8; 16],
    max_up: i32,
    max_down: i32,
    up: RttBuffer,
    down: RttBuffer,
}

const UP_LEN: usize = 1024;
const DOWN_LEN: usize = 64;

static mut UP_STORE: [u8; UP_LEN] = [0; UP_LEN];
static mut DOWN_STORE: [u8; DOWN_LEN] = [0; DOWN_LEN];
static NAME: &[u8; 9] = b"Terminal\0";

static mut CONTROL: RttControl = RttControl {
    id: [0; 16],
    max_up: 0,
    max_down: 0,
    up: RttBuffer { name: core::ptr::null(), buf: core::ptr::null_mut(), size: 0, wr: 0, rd: 0, flags: 0 },
    down: RttBuffer { name: core::ptr::null(), buf: core::ptr::null_mut(), size: 0, wr: 0, rd: 0, flags: 0 },
};

/// Build the control block. The magic id is written LAST so a probe
/// scanning mid-boot can never find a half-formed block.
pub fn init() {
    unsafe {
        let c = addr_of_mut!(CONTROL);
        (*c).max_up = 1;
        (*c).max_down = 1;
        (*c).up = RttBuffer {
            name: NAME.as_ptr(),
            buf: addr_of_mut!(UP_STORE) as *mut u8,
            size: UP_LEN as u32,
            wr: 0,
            rd: 0,
            flags: 0, // no-block: drop when full
        };
        (*c).down = RttBuffer {
            name: NAME.as_ptr(),
            buf: addr_of_mut!(DOWN_STORE) as *mut u8,
            size: DOWN_LEN as u32,
            wr: 0,
            rd: 0,
            flags: 0,
        };
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        // "SEGGER RTT" split so the MAGIC never appears in flash
        // (the probe would find the load image before the live block).
        let mut id = *b"SEGG\0\0\0\0\0\0\0\0\0\0\0\0";
        id[4..10].copy_from_slice(b"ER RTT");
        write_volatile(addr_of_mut!((*c).id), id);
    }
}

/// Push one byte to the host; silently dropped when the buffer is
/// full (a console that can block is worse than one that can lose).
pub fn putc(b: u8) {
    unsafe {
        let c = addr_of_mut!(CONTROL);
        if read_volatile(addr_of!((*c).id[0])) != b'S' {
            return; // not initialized yet
        }
        let wr = read_volatile(addr_of!((*c).up.wr));
        let next = (wr + 1) % UP_LEN as u32;
        if next == read_volatile(addr_of!((*c).up.rd)) {
            return; // full: host not listening or not draining
        }
        write_volatile((addr_of_mut!(UP_STORE) as *mut u8).add(wr as usize), b);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        write_volatile(addr_of_mut!((*c).up.wr), next);
    }
}

/// One byte from the host, if any arrived.
pub fn try_read() -> Option<u8> {
    unsafe {
        let c = addr_of_mut!(CONTROL);
        let rd = read_volatile(addr_of!((*c).down.rd));
        if rd == read_volatile(addr_of!((*c).down.wr)) {
            return None;
        }
        let b = read_volatile((addr_of!(DOWN_STORE) as *const u8).add(rd as usize));
        write_volatile(addr_of_mut!((*c).down.rd), (rd + 1) % DOWN_LEN as u32);
        Some(b)
    }
}
