//! ERU0: edge detection on a pin, without polling it.
//!
//! The Event Request Unit is the part's interrupt router for pin edges
//! and a few internal signals. Each of its four channels picks one of
//! four A inputs and one of four B inputs, combines them, detects a
//! rising or falling edge, and latches a flag that can also be routed
//! onward as an interrupt.
//!
//! **Which pin reaches which channel is fixed silicon**, and the map is
//! not in the CMSIS header: it is in Infineon's `xmc4_eru_map.h`. The
//! important consequence for this board is that **no P14 or P15 pin
//! appears in that map at all**, because those are the analog ports.
//! The Relax Kit's two buttons are on P15.13 and P15.12, so they cannot
//! raise a pin interrupt no matter how the ERU is configured, and the
//! plan this board's notes used to carry (replace the polled button
//! with an ERU interrupt) was never possible. Reading the map before
//! writing the driver would have found that; reading the driver's
//! registers would not.
//!
//! Only the flag is exposed so far, not interrupt routing: an edge sets
//! a bit that survives until cleared, which is what a driver waiting on
//! a line actually needs, and it is what can be proven on a board with
//! nothing wired to its ERU-capable pins.

use core::ptr::{read_volatile, write_volatile};

/// ERU0 lives inside the SCU's address space and has no clock gate of
/// its own; ERU1 is the one with a gate.
const ERU0: usize = 0x5000_4800;
const EXISEL: usize = ERU0 + 0x00;
const EXICON: usize = ERU0 + 0x10; // four registers, one per channel

const EXICON_PE: u32 = 1 << 0;
const EXICON_LD: u32 = 1 << 1;
const EXICON_RE: u32 = 1 << 2;
const EXICON_FE: u32 = 1 << 3;
const EXICON_FL: u32 = 1 << 7;
const EXICON_SS_SHIFT: u32 = 8;

/// Which input of the pair feeds the channel. Which pin each one is
/// depends on the channel; see the module note.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Input {
    A0,
    A1,
    A2,
    A3,
    B0,
    B1,
    B2,
    B3,
}

/// Which edge raises the flag.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Rising,
    Falling,
    Both,
}

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn exicon(channel: usize) -> usize {
    EXICON + channel * 4
}

/// Watch `input` on `channel` (0 to 3) for `edge`.
///
/// The flag latches and stays set until [`clear`] takes it, so an edge
/// cannot be missed between polls. Nothing here touches the pin: the
/// caller decides whether it is an input, an output being watched, or
/// an alternate function.
pub fn watch(channel: usize, input: Input, edge: Edge) {
    if channel > 3 {
        return;
    }
    // EXISEL holds two 2-bit selects per channel, A then B.
    let (which, sel, source) = match input {
        Input::A0 => (0, 0, 0),
        Input::A1 => (0, 1, 0),
        Input::A2 => (0, 2, 0),
        Input::A3 => (0, 3, 0),
        Input::B0 => (1, 0, 1),
        Input::B1 => (1, 1, 1),
        Input::B2 => (1, 2, 1),
        Input::B3 => (1, 3, 1),
    };
    let shift = (channel as u32 * 4) + which * 2;
    set(EXISEL, (reg(EXISEL) & !(0b11 << shift)) | (sel << shift));

    let edges = match edge {
        Edge::Rising => EXICON_RE,
        Edge::Falling => EXICON_FE,
        Edge::Both => EXICON_RE | EXICON_FE,
    };
    // LD stays clear so the flag latches rather than following the
    // input; PE enables the trigger pulse toward the output gating
    // unit, which costs nothing when nothing is listening and is what
    // an interrupt would need later.
    set(exicon(channel), edges | EXICON_PE | (source << EXICON_SS_SHIFT));
}

/// Whether an edge has been seen since the last [`clear`].
pub fn fired(channel: usize) -> bool {
    channel <= 3 && reg(exicon(channel)) & EXICON_FL != 0
}

/// Take the flag down again.
///
/// Writing 0 to `FL` clears it only while `LD` is set, so this pulses
/// `LD`: the manual's "modify status flag" path. Clearing by writing
/// the flag bit alone does nothing, which looks like an edge that will
/// not go away.
pub fn clear(channel: usize) {
    if channel > 3 {
        return;
    }
    let v = reg(exicon(channel));
    set(exicon(channel), (v | EXICON_LD) & !EXICON_FL);
    set(exicon(channel), v & !EXICON_LD & !EXICON_FL);
}
