//! The Cortex-M4: its image, its doorbell and its lifecycle.
//!
//! Split out of this board's `main.rs`. See ADR 0003.

use board_current as board;

static M4_IMAGE: &[u8] = include_bytes!(env!("THYRA_M4_IMAGE"));

/// The image has to fit the window it is copied into, and nothing else
/// was checking: the copy would simply run past the end of it. Const,
/// so an M4 that outgrows its window fails the build rather than the
/// board.
const _: () = assert!(
    include_bytes!(env!("THYRA_M4_IMAGE")).len() <= board::M4_IMAGE_MAX,
    "the M4 image is larger than M4_IMAGE_MAX (board.dts)"
);

// ---- the doorbell ----------------------------------------------------------
// Two cores sharing memory still need to be told when to look at it.
// Without that, the side waiting for a message has to wake up and check
// on its own schedule, and whatever interval it picks is latency added
// to every message: this board's `prime` roundtrip cost 92 ticks
// against 71 of actual work, and the difference was entirely waiting to
// notice. The MU is what the SoC provides instead.

/// The MU's clock gate. `0x4270` in the CCM, and the gates are 0x10
/// apart from 0x4000, which makes it gate 39. The bootloader opens the
/// gates it needs and no others, and it does not use the MU.
const CCGR_MU: usize = 39;

/// This core's side of the MU.
///
/// SAFETY: the address comes from this board's device tree.
static MU: thyra_drivers::imx7::mu::Mu = unsafe { thyra_drivers::imx7::mu::Mu::new(board::MU_A.base) };

/// The M4's side, which this core can also see. Only bring-up reads it:
/// checking that a ring on side A really does arrive on side B is how
/// the register offsets and the bit numbering get confirmed without the
/// M4 having to be part of the experiment.
///
/// SAFETY: as above.
static MU_PEER: thyra_drivers::imx7::mu::Mu =
    unsafe { thyra_drivers::imx7::mu::Mu::new(board::MU_B.base) };

/// Doorbell 0 carries "there is something in shared memory for you".
/// The MU has four and the other three are unclaimed; one is enough
/// while the payload says everything and the ring says nothing.
const DOORBELL: u32 = 0;

fn mu_clock_on() {
    // SAFETY: the CCM base is the board's, and gate 39 is the MU's.
    unsafe { thyra_drivers::imx7::ccm::ccgr_on(board::CCM.base, CCGR_MU) };
}

/// Doorbells taken here. One per message, which is the number worth
/// checking: a doorbell that is never acknowledged is level-triggered
/// into a permanent storm, and from the other core a storming peer
/// looks exactly like a very fast one.
static DOORBELLS_TAKEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The M4 rang. Nothing here needs to know what about: the message is
/// in shared memory and the kernel's IPC layer is what reads it. This
/// only has to clear the interrupt and say that something happened.
fn mu_doorbell() {
    DOORBELLS_TAKEN.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    MU.ack_all();
    thyra_kernel::ipc::doorbell_isr();
}

/// Tell the M4 to look at shared memory. This is `BootInfo::ipc_notify`.
pub(crate) fn ring_m4() {
    MU.ring(DOORBELL);
}

/// Open the doorbell in both directions on this side.
///
/// The clock first, because the block is dead without it and reads back
/// as zeroes, which looks like the wrong address. Then acknowledge
/// anything left ringing from a previous boot: DDR and the MU both
/// survive our reset, and a stale pending bit under a level-triggered
/// interrupt is an immediate storm.
pub(crate) fn mu_init() {
    mu_clock_on();
    MU.ack_all();
    MU.listen(DOORBELL);
    if let Some(intid) = board::MU_A.irq {
        thyra_arch_armv7a::irq_register(intid as usize, mu_doorbell);
    }
}

thyra_cmd::command!("mu", "mu [ring]: the A7 <-> M4 doorbell", |args| {
    use thyra_drivers::imx7::ccm;

    // SAFETY: reading this board's own clock gate.
    let gated = !unsafe { ccm::ccgr_is_on(board::CCM.base, CCGR_MU) };
    if gated {
        thyra_kernel::kprintln!("mu: clock gate was shut; opening it");
        mu_clock_on();
    }

    match args.trim() {
        // Ring side A and look at side B. They are two halves of one
        // block, so this proves the offsets, the bit numbering and the
        // clock in a single step, with nothing on the other core
        // needing to be right. It deliberately does not acknowledge:
        // that belongs to the receiving side, and leaving it ringing is
        // what makes the interrupt it raises there observable.
        "ring" => {
            MU.ring(DOORBELL);
            thyra_kernel::kprintln!(
                "mu: rang doorbell {DOORBELL} on side A, side B {}",
                if MU_PEER.pending(DOORBELL) { "sees it" } else { "DID NOT see it" },
            );
        }
        // Acknowledge on the M4's behalf, for bring-up.
        "ack" => {
            let mask = MU_PEER.ack_all();
            thyra_kernel::kprintln!("mu: acknowledged side B doorbells {mask:#x}");
        }
        _ => {}
    }

    let (asr, acr) = MU.raw();
    let (bsr, bcr) = MU_PEER.raw();
    thyra_kernel::kprintln!(
        "  side A (ours, INTID {}): SR {asr:#010x} CR {acr:#010x}",
        board::MU_A.irq.unwrap_or(0),
    );
    thyra_kernel::kprintln!(
        "  doorbells taken here: {}",
        DOORBELLS_TAKEN.load(core::sync::atomic::Ordering::Relaxed),
    );
    // The M4's half, which this core can read but does not own. A ring
    // showing as outstanding here is the normal state during traffic
    // rather than a fault: every message over a shared channel rings,
    // and the read lands in the microseconds before the M4 takes it.
    // The M4's own `mu` command is the authority on its side.
    thyra_kernel::kprintln!(
        "  side B (the M4's, its NVIC {}): SR {bsr:#010x} CR {bcr:#010x}",
        board::MU_B.irq.unwrap_or(0),
    );
});

const OCRAM_S: usize = 0x0018_0000;
const SRC_M4RCR: usize = 0x3039_000C;
const M4_HOLD_RESET: u32 = 1 << 0;
const M4_ENABLE: u32 = 1 << 3;

pub(crate) static M4_RING: thyra_drivers::ncring::NcRing =
    unsafe { thyra_drivers::ncring::NcRing::at(board::M4_LOG_RING_ADDR) };

pub(crate) fn m4_running() -> bool {
    let rcr = unsafe { core::ptr::read_volatile(SRC_M4RCR as *const u32) };
    rcr & M4_ENABLE != 0 && rcr & M4_HOLD_RESET == 0
}

pub(crate) fn m4_start() {
    use thyra_arch_armv7a::{dcache_clean, dcache_invalidate};
    // Ring first: the M4's boot gate is the ring magic.
    M4_RING.reset(dcache_clean);
    // Image into its DDR home, written back so the M4 (uncached) sees it.
    unsafe {
        core::ptr::copy_nonoverlapping(
            M4_IMAGE.as_ptr(),
            board::M4_IMAGE_ADDR as *mut u8,
            M4_IMAGE.len(),
        );
    }
    dcache_clean(board::M4_IMAGE_ADDR, M4_IMAGE.len());
    // Boot words: SP and PC from the image's vector table.
    unsafe {
        let sp = core::ptr::read_volatile(board::M4_IMAGE_ADDR as *const u32);
        let pc = core::ptr::read_volatile((board::M4_IMAGE_ADDR + 4) as *const u32);
        core::ptr::write_volatile(OCRAM_S as *mut u32, sp);
        core::ptr::write_volatile((OCRAM_S + 4) as *mut u32, pc);
    }
    dcache_clean(OCRAM_S, 8);
    dcache_invalidate(board::M4_LOG_RING_ADDR, thyra_drivers::ncring::RING_SIZE);
    unsafe {
        let rcr = core::ptr::read_volatile(SRC_M4RCR as *const u32);
        core::ptr::write_volatile(
            SRC_M4RCR as *mut u32,
            (rcr & !M4_HOLD_RESET) | M4_ENABLE,
        );
    }
}

pub(crate) fn m4_stop() {
    unsafe {
        let rcr = core::ptr::read_volatile(SRC_M4RCR as *const u32);
        core::ptr::write_volatile(SRC_M4RCR as *mut u32, rcr | M4_HOLD_RESET);
    }
}

// Same command vocabulary as every AMP board (`core start|stop|
// restart`): the DISCO drives its M4 through a shared-SRAM boot gate,
// this board drives its M4 through the SRC. One UX, per-board
// mechanism.
thyra_cmd::command!("core", "core [start|stop|restart]: peer core lifecycle", |args| {
    match args.trim() {
        "" => thyra_kernel::kprintln!(
            "M4 {} (image {} bytes)",
            if m4_running() { "running" } else { "held in reset" },
            M4_IMAGE.len()
        ),
        "start" => {
            if m4_running() {
                return thyra_kernel::kprintln!("M4 already running (`core restart`?)");
            }
            m4_start();
            thyra_kernel::kprintln!("M4 released (console follows via the log ring)");
        }
        "stop" => {
            m4_stop();
            thyra_kernel::kprintln!("M4 held in reset");
        }
        "restart" => {
            m4_stop();
            thyra_kernel::sched::sleep_ms(10);
            m4_start();
            thyra_kernel::kprintln!("M4 restarted");
        }
        _ => thyra_kernel::kprintln!("usage: core [start|stop|restart]"),
    }
});

/// Forward the M4's console ring to the real UART, line-buffered, with
/// the cache maintenance the non-coherent link needs.
pub(crate) static M4_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

pub(crate) fn m4_pump() {
    use thyra_arch_armv7a::{dcache_clean, dcache_invalidate};
    let mut buf = [0u8; 256];
    let mut line = [0u8; 160];
    let mut n = 0;
    loop {
        let got = M4_RING.drain(dcache_invalidate, dcache_clean, &mut buf);
        for &b in &buf[..got] {
            line[n] = b;
            n += 1;
            if b == b'\n' || n == line.len() {
                thyra_kernel::kprint!("m4: ");
                thyra_kernel::console::emit_raw(&line[..n]);
                n = 0;
            }
        }
        thyra_kernel::sched::sleep(2);
    }
}

