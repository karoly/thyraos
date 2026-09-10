//! The die's own serial: the one number on an H7 that is this chip's
//! and no other chip's.
//!
//! ST programs 96 bits at 0x1FF1_E800 during test (RM0399 "Unique
//! device ID register"): a wafer lot, a wafer number, and the die's
//! coordinates on it. It is read-only, present on every part, and
//! needs no clock or bring-up, which makes it the natural source for
//! [`thyra_kernel::machine`] and so for this board's MAC address.

use core::ptr::read_volatile;

use thyra_kernel::machine::Source;

const UID: usize = 0x1FF1_E800;

/// The 96-bit unique id, as [`thyra_kernel::machine::IdSource`] wants
/// it.
pub fn machine_id(out: &mut [u8; 16]) -> Option<(usize, Source)> {
    // SAFETY: a read-only 12-byte field in the system region, mapped
    // on every part in the family and needing no clock.
    let words = unsafe {
        [
            read_volatile(UID as *const u32),
            read_volatile((UID + 4) as *const u32),
            read_volatile((UID + 8) as *const u32),
        ]
    };
    // All-zero or all-one is what a part reads back when the field is
    // not there, which is not a serial. Nothing in the family is
    // expected to do that, but taking it for an identity would give
    // every such part the same one.
    if words == [0; 3] || words == [0xFFFF_FFFF; 3] {
        return None;
    }
    for (i, w) in words.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    Some((12, Source::Board))
}
