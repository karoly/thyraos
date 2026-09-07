//! Bringing the second A7 core up and scheduling on it.
//!
//! Split out of this board's `main.rs`. See ADR 0003.

use crate::m4::{m4_running, m4_start};

// ---- the second A7 ---------------------------------------------------------
// Releasing a core and scheduling on it are separate problems, and this
// is the first: power the core's domain, point it at the arch's
// secondary entry, and let it out of reset. What it does once it gets
// there is not board-specific and lives in the arch.
//
// The core arrives with its MMU and caches off, adopts core 0's
// translation tables, and joins the coherency domain. Its online bit is
// the proof that it did: an ordinary atomic in ordinary cacheable
// memory, with no cache maintenance on either side, which is exactly
// what could not work under the bootloader's non-shareable map.
//
// Register facts from this SoC's reference manual, cross-checked
// against U-Boot's i.MX7 support.

const SRC_BASE: usize = 0x3039_0000;
/// Core reset control. Bit 1 releases A7 core 1.
const SRC_A7RCR1: usize = SRC_BASE + 0x008;
const A7_CORE1_ENABLE: u32 = 1 << 1;
/// Where core `n` starts: `SRC_GPR1 + n * 8`, so core 1 reads GPR3.
const SRC_CORE1_ENTRY: usize = SRC_BASE + 0x07c;

/// The power controller. A core released from reset without its power
/// domain up simply does not run.
const GPC_BASE: usize = 0x303a_0000;
const GPC_PGC_C1: usize = GPC_BASE + 0x840;
const GPC_CPU_PGC_SW_PUP_REQ: usize = GPC_BASE + 0x0f0;
const PUP_REQ_CORE1: u32 = 1 << 1;

/// Power up core 1's domain and let it out of reset.
fn a7_core1_start() {
    // Everything core 1 reads before its MMU is on has to be in DRAM
    // rather than in core 0's cache: its index, its stacks, and the
    // table it is about to adopt.
    thyra_arch_armv7a::prepare_secondary(1);
    let entry = thyra_arch_armv7a::secondary_entry() as u32;

    // SAFETY: core 1 is still in reset, so nothing else is using any of
    // this; these are the SoC's own reset and power registers.
    unsafe {
        core::ptr::write_volatile(SRC_CORE1_ENTRY as *mut u32, entry);

        // Power domain first. The GPC wants its per-core gate opened,
        // the request raised, and the gate shut again once the request
        // clears itself.
        core::ptr::write_volatile(GPC_PGC_C1 as *mut u32, 1);
        let req = core::ptr::read_volatile(GPC_CPU_PGC_SW_PUP_REQ as *const u32);
        core::ptr::write_volatile(GPC_CPU_PGC_SW_PUP_REQ as *mut u32, req | PUP_REQ_CORE1);
        let mut spins = 0u32;
        while core::ptr::read_volatile(GPC_CPU_PGC_SW_PUP_REQ as *const u32) & PUP_REQ_CORE1 != 0 {
            spins += 1;
            if spins > 1_000_000 {
                thyra_kernel::kprintln!("smp: the power-up request never cleared");
                break;
            }
        }
        core::ptr::write_volatile(GPC_PGC_C1 as *mut u32, 0);

        let rcr = core::ptr::read_volatile(SRC_A7RCR1 as *const u32);
        core::ptr::write_volatile(SRC_A7RCR1 as *mut u32, rcr | A7_CORE1_ENABLE);
    }
}

/// Whether core 1 has been let out of reset, which is a different
/// question from whether it got anywhere.
fn a7_core1_released() -> bool {
    // SAFETY: reading the SoC's reset controller.
    unsafe { core::ptr::read_volatile(SRC_A7RCR1 as *const u32) & A7_CORE1_ENABLE != 0 }
}

pub(crate) static SMP_UP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

/// Bring the board's other cores up, and say how it went.
pub(crate) fn smp_bring_up() {
    let cores = thyra_kernel::sched::core_count();
    if cores > 1 && !a7_core1_released() {
        a7_core1_start();
    }
    for _ in 0..20 {
        if thyra_arch_armv7a::online_mask() & 2 != 0 {
            break;
        }
        thyra_kernel::sched::sleep_ms(5);
    }
    let mask = thyra_arch_armv7a::online_mask();
    let online = (0..cores).filter(|c| mask & (1 << c) != 0).count();
    thyra_kernel::kprintln!("smp: {online} of {cores} cores scheduling");

    // The M4 too, now that there is a shared region for it to answer
    // over. It is not one of ours to schedule on: it runs its own
    // kernel and the platform's peer services live there, so leaving it
    // in reset means `ps`, `lscore` and `prime` have nobody to ask.
    //
    // After the A7 pair, deliberately. `chan-init` resets the channels
    // and it has certainly run by now; the M4 comes up straight into
    // them. `core stop` still takes it away again.
    if !m4_running() {
        m4_start();
    }
}

/// Two unpinned spinners at once: proof that the second core executes
/// kernel threads rather than merely running. With one ready list and
/// every idle core scanning it, spreading is supposed to be automatic,
/// and a `ps` snapshot cannot show it: `ps` holds the kernel lock while
/// it prints, so the other core is always caught waiting for it.
static SPINNERS: [thyra_kernel::task::Task<4096>; 2] =
    [const { thyra_kernel::task::Task::new() }; 2];

fn spinner() {
    let t0 = thyra_kernel::timer::ticks();
    while thyra_kernel::timer::ticks().wrapping_sub(t0) < 100 {
        core::hint::spin_loop();
    }
}

fn smp_spin() {
    let mut ids = [None; 2];
    for (i, t) in SPINNERS.iter().enumerate() {
        match t.spawn("spinner", 2, spinner) {
            Ok(id) => ids[i] = Some(id),
            Err(e) => thyra_kernel::kprintln!("  spinner {i}: spawn failed ({e:?})"),
        }
    }
    // Long enough to be picked up, short enough to still be running.
    thyra_kernel::sched::sleep_ms(50);
    let (entries, spins) = thyra_kernel::sched::lock_stats();
    thyra_kernel::sched::threads(|id, name, state, _p, _b| {
        if name == "spinner" {
            match thyra_kernel::sched::thread_core(id) {
                Some(c) => thyra_kernel::kprintln!("  spinner {}: {state} on c{c}", id.index()),
                None => thyra_kernel::kprintln!("  spinner {}: {state}, no core", id.index()),
            }
        }
    });
    let _ = &ids;
    thyra_kernel::kprintln!("  kernel lock: {entries} sections, {spins} had to wait");
    for (i, id) in ids.iter().enumerate() {
        if let Some(id) = id {
            thyra_kernel::sched::join(*id);
            SPINNERS[i].release();
        }
    }
}

thyra_cmd::command!("smp", "smp [start|spin]: the second A7", |args| {
    use thyra_arch_armv7a as arch;

    if args.trim() == "spin" {
        return smp_spin();
    }
    if args.trim() == "start" {
        if a7_core1_released() {
            thyra_kernel::kprintln!("smp: core 1 is already out of reset");
        } else {
            a7_core1_start();
            thyra_kernel::kprintln!("smp: core 1 released at {:#010x}", arch::secondary_entry());
            // It has a table to adopt and a cache to invalidate before
            // it can report anything, none of which takes long.
            for _ in 0..20 {
                if arch::online_mask() & 2 != 0 {
                    break;
                }
                thyra_kernel::sched::sleep_ms(5);
            }
        }
    }

    // Whichever core the shell landed on, which is itself the report:
    // this command runs as an ordinary thread and the scheduler puts it
    // wherever there is room.
    thyra_kernel::kprintln!(
        "this thread: MPIDR {:#010x}, scheduler index {}",
        arch::mpidr(),
        arch::core_id(),
    );
    let online = arch::online_mask();
    match (online & 2 != 0, arch::core_mpidr(1), a7_core1_released()) {
        // The MPIDR is core 1's own report, read back out of ordinary
        // cacheable memory. That it arrived at all is the coherency
        // result; the value is only the signature on it.
        (true, Some(m), _) => thyra_kernel::kprintln!(
            "core 1: online, MPIDR {m:#010x}, running on core 0's tables"
        ),
        (_, _, false) => thyra_kernel::kprintln!("core 1: held in reset (try `smp start`)"),
        _ => thyra_kernel::kprintln!("core 1: released but never reported in"),
    }
    thyra_kernel::kprintln!("online mask {online:#04x}");
    for c in 0..thyra_kernel::sched::core_count() {
        let (n, last) = arch::irq_stats(c);
        match last {
            Some(i) => thyra_kernel::kprintln!("  c{c}: {n} interrupts, last intid {i}"),
            None => thyra_kernel::kprintln!("  c{c}: no interrupts taken"),
        }
    }
});

