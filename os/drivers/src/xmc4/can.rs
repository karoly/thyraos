//! MultiCAN+: one node, two message objects, internal loopback.
//!
//! Enough to prove the controller and to carry a frame, not a general
//! CAN stack. What is here is the part that is awkward to get right
//! from the register map alone:
//!
//! - **Message objects are allocated by a command panel, not by a
//!   register write.** An object belongs to a list, list 0 is the free
//!   pool, and node `n` owns list `n + 1`. Moving one is panel command
//!   2 with the object in `PANAR1` and the list in `PANAR2`, issued
//!   only while the panel is not busy. An object left in the free list
//!   is inert however carefully its own registers are programmed.
//! - **`MOCTR` is a set/reset register, not a value.** Bits 0 to 11
//!   clear a flag and bits 16 to 27 set the same flags, so a
//!   configuration is written as one word of "set these, clear those"
//!   and never read-modify-written.
//! - **Loopback is a bus between nodes, not self-reception.** Setting
//!   `NPCR.LBM` puts a node on an internal CAN bus that every other
//!   looped-back node shares; it does not make a node hear itself, any
//!   more than a real CAN node hears its own frame. So this uses two
//!   nodes, 0 transmitting and 1 receiving, which is what the manual's
//!   own example does. A single node with LBM set and a transmit
//!   request pending simply sits there: TXRQ stays high, TXOK never
//!   comes, and no error is reported, because nothing is wrong.
//! - **`MCR.CLKSEL` selects the kernel clock** and is separate from
//!   the fractional divider. Without it the divider is configured and
//!   the protocol engine still has no clock.
//! - **`MOAR.PRI` must be non-zero.** Zero is not a priority, it is an
//!   object that never arbitrates.
//!
//! Register facts from the XMC4700 CMSIS header; the allocation and
//! enable sequences follow Infineon's own `xmc_can.c`.

use core::ptr::{read_volatile, write_volatile};

use super::scu;

const CAN: usize = 0x4801_4000;
const CLC: usize = CAN + 0x00;
const FDR: usize = CAN + 0x0C;
const PANCTR: usize = CAN + 0x1C4;

/// Node 0's registers; nodes are 0x100 apart.
const NODE0: usize = 0x4801_4200;
const N_NCR: usize = 0x00;
const N_NSR: usize = 0x04;
const N_NPCR: usize = 0x0C;
const N_NBTR: usize = 0x10;

/// Message objects, 32 bytes each.
const MO_BASE: usize = 0x4801_5000;
const MO_MOFCR: usize = 0x00;
const MO_MOAMR: usize = 0x0C;
const MO_MODATAL: usize = 0x10;
const MO_MODATAH: usize = 0x14;
const MO_MOAR: usize = 0x18;
const MO_MOSTAT: usize = 0x1C; // reads status, writes control
const MO_MOCTR: usize = 0x1C;

const CLC_DISR: u32 = 1 << 0;
const CLC_DISS: u32 = 1 << 1;

const FDR_DM_NORMAL: u32 = 1 << 14;

const MCR: usize = CAN + 0x1C8;
/// The kernel clock select; 1 is the module's own clock.
const MCR_CLKSEL: u32 = 1;

/// Arbitration priority. Any non-zero value; 1 is "list order".
const MOAR_PRI: u32 = 1 << 30;

const SET_NEWDAT: u32 = 1 << 19;

/// Both busy bits: the panel is unavailable while either is set.
const PANCTR_BUSY: u32 = (1 << 8) | (1 << 9);
const PANCMD_STATIC_ALLOCATE: u32 = 0x02;

const NCR_INIT: u32 = 1 << 0;
const NCR_CCE: u32 = 1 << 6;
const NPCR_LBM: u32 = 1 << 8;

const NSR_TXOK: u32 = 1 << 3;
const NSR_RXOK: u32 = 1 << 4;
const NSR_LEC: u32 = 0x7;

// MOCTR: the low half clears, the high half sets, same bit order.
const RES_RXPND: u32 = 1 << 0;
const RES_NEWDAT: u32 = 1 << 3;
const RES_MSGVAL: u32 = 1 << 5;
const RES_RTSEL: u32 = 1 << 6;
const RES_RXEN: u32 = 1 << 7;
const RES_TXRQ: u32 = 1 << 8;
const RES_TXEN0: u32 = 1 << 9;
const RES_TXEN1: u32 = 1 << 10;
const RES_DIR: u32 = 1 << 11;
const SET_MSGVAL: u32 = 1 << 21;
const SET_RXEN: u32 = 1 << 23;
const SET_TXRQ: u32 = 1 << 24;
const SET_TXEN0: u32 = 1 << 25;
const SET_TXEN1: u32 = 1 << 26;
const SET_DIR: u32 = 1 << 27;

const MOSTAT_NEWDAT: u32 = 1 << 3;

/// The module's clock gate and reset, both bit 4 of the second set.
const PERIPH1_MCAN: u32 = 1 << 4;

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn mo(n: usize, off: usize) -> usize {
    MO_BASE + n * 0x20 + off
}

fn spin<F: Fn() -> bool>(f: F) -> bool {
    for _ in 0..1_000_000u32 {
        if f() {
            return true;
        }
    }
    false
}

/// Move message object `mo_num` into node `node`'s list.
fn allocate(mo_num: u32, node: u32) -> bool {
    if !spin(|| reg(PANCTR) & PANCTR_BUSY == 0) {
        return false;
    }
    set(PANCTR, PANCMD_STATIC_ALLOCATE | (mo_num << 16) | ((node + 1) << 24));
    spin(|| reg(PANCTR) & PANCTR_BUSY == 0)
}

/// Bring nodes 0 and 1 up on the internal loopback bus, with object 0
/// transmitting from node 0 and object 1 receiving on node 1, both on
/// identifier `id`.
///
/// `periph_hz` is the clock feeding the module's divider. The bit rate
/// is nominal: nothing outside the part hears it, so it only has to be
/// a rate the nodes can run.
pub fn loopback_up(periph_hz: u32, id: u32) -> bool {
    scu::enable_set1(PERIPH1_MCAN);
    set(CLC, reg(CLC) & !CLC_DISR);
    if !spin(|| reg(CLC) & CLC_DISS == 0) {
        return false;
    }

    // Normal divider mode: f_CAN = f_periph / (1024 - STEP).
    let step = 1024u32.saturating_sub(periph_hz / 8_000_000).min(1023);
    set(FDR, FDR_DM_NORMAL | step);
    set(MCR, MCR_CLKSEL);

    // 16 time quanta per bit: 1 sync + 13 + 2, prescaler 8.
    let timing = 7 | (1 << 6) | (12 << 8) | (1 << 12);
    for node in [NODE0, NODE0 + 0x100] {
        set(node + N_NCR, NCR_INIT | NCR_CCE);
        set(node + N_NPCR, NPCR_LBM);
        set(node + N_NBTR, timing);
    }

    // Object 0 to node 0's list, object 1 to node 1's.
    if !allocate(0, 0) || !allocate(1, 1) {
        return false;
    }

    // Transmit: standard identifier, direction out, both transmit
    // enables (one is the node's, one is the object's).
    set(mo(0, MO_MOCTR), SET_DIR | SET_TXEN0 | SET_TXEN1 | SET_MSGVAL);
    set(mo(0, MO_MOFCR), 0); // DLC written per frame
    set(mo(0, MO_MOAR), MOAR_PRI | ((id & 0x7ff) << 18));

    // Receive: same identifier, receive enabled.
    set(mo(1, MO_MOCTR), SET_RXEN | SET_MSGVAL);
    set(mo(1, MO_MOFCR), 0);
    set(mo(1, MO_MOAR), MOAR_PRI | ((id & 0x7ff) << 18));

    // Start both nodes.
    for node in [NODE0, NODE0 + 0x100] {
        set(node + N_NCR, reg(node + N_NCR) & !(NCR_INIT | NCR_CCE));
        set(node + N_NSR, 0);
    }
    true
}

/// Send up to 8 bytes from the transmit object and wait for the
/// receive object to report them. Returns what came back.
pub fn loopback_frame(data: &[u8]) -> Option<([u8; 8], usize)> {
    let len = data.len().min(8);
    let mut lo = 0u32;
    let mut hi = 0u32;
    for (i, &b) in data.iter().take(len).enumerate() {
        if i < 4 {
            lo |= (b as u32) << (i * 8);
        } else {
            hi |= (b as u32) << ((i - 4) * 8);
        }
    }

    set(mo(1, MO_MOCTR), RES_NEWDAT | RES_RXPND);
    set(mo(0, MO_MOFCR), (len as u32) << 24);
    set(mo(0, MO_MODATAL), lo);
    set(mo(0, MO_MODATAH), hi);
    // NEWDAT alongside TXRQ: the object is announcing fresh data,
    // which is what the manual's own sequence sends.
    set(mo(0, MO_MOCTR), SET_TXRQ | SET_NEWDAT);

    if !spin(|| reg(mo(1, MO_MOSTAT)) & MOSTAT_NEWDAT != 0) {
        return None;
    }
    let (rl, rh) = (reg(mo(1, MO_MODATAL)), reg(mo(1, MO_MODATAH)));
    let rlen = ((reg(mo(1, MO_MOFCR)) >> 24) & 0xf) as usize;
    let mut out = [0u8; 8];
    for i in 0..8 {
        out[i] = if i < 4 { (rl >> (i * 8)) as u8 } else { (rh >> ((i - 4) * 8)) as u8 };
    }
    Some((out, rlen.min(8)))
}

/// `(node 0 transmitted, node 1 received, worst last-error code)`.
pub fn node_status() -> (bool, bool, u32) {
    let tx = reg(NODE0 + N_NSR);
    let rx = reg(NODE0 + 0x100 + N_NSR);
    (tx & NSR_TXOK != 0, rx & NSR_RXOK != 0, (tx & NSR_LEC).max(rx & NSR_LEC))
}
