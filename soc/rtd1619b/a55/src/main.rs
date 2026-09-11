//! ThyraOS on the Realtek RTD1619B's four Cortex-A55 cores, on
//! whichever board the build selects (`bsp/<board>`, the crate's board
//! feature).
//!
//! Chainloaded by the board's U-Boot 2024.01, which hands off at EL2:
//! `loady 0x10000000`, `dcache flush`, `icache off`, `go`. UART0 is
//! U-Boot's own console (460800 8N1) and is left configured.
//!
//! Run: `cargo xtask run t3 [--example NAME]`.

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::uart16550::Uart16550;
use thyra_kernel::BootInfo;

// Pull thyra-platform in: its commands and tasks self-register through
// linker sections, which the linker keeps only if the crate is
// referenced. This kernel drives no storage, so what it mounts at `/`
// is the read-only volume its tree declares and this build links in.
#[used]
static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

/// UART0, Synopsys DW 16550 with 32-bit register spacing.
static UART: Uart16550 =
    unsafe { Uart16550::new(board::CONSOLE.mmio.base, board::CONSOLE.reg_shift as usize) };

fn putc(b: u8) {
    UART.write_byte(b);
}

fn irq_init() {
    thyra_arch_aarch64::init_irqs_and_timer_gicv3(board::GICD.base, board::GICR.base);
    thyra_arch_aarch64::init_ipi();
}

static INPUT_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        while let Some(b) = UART.read_byte() {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep(2);
    }
}

// ---- SMP bring-up (roadmap M7, first slice) --------------------------------
// The A55s are started through PSCI (`enable-method = "psci"`,
// `method = "smc"` in the vendor tree; MPIDRs 0x0/0x100/0x200/0x300, so
// core N is affinity level 1). A started core replays the primary's MMU
// on its own stack, wakes its GIC redistributor and reports itself
// online; it parks there until the scheduler learns to place work on it.

/// MPIDR of core `n` on this SoC (verified against rtd16xx.dtsi).
fn mpidr_of(core: u64) -> u64 {
    core << 8
}

thyra_cmd::command!("core", "core [start N|status]: secondary A55 bring-up", |args| {
    let mut w = args.split_whitespace();
    match (w.next(), w.next()) {
        (None, _) | (Some("status"), _) => {
            let mask = thyra_arch_aarch64::online_mask();
            thyra_kernel::kprintln!("  core  state");
            for n in 0..board::CPUS.len() {
                thyra_kernel::kprintln!(
                    "  {:<5} {}",
                    board::CPUS[n].name,
                    if n == 0 {
                        "running ThyraOS (primary)"
                    } else if mask & (1 << n) != 0 {
                        "online, scheduling (idle when no work fits)"
                    } else {
                        "held by firmware"
                    }
                );
            }
        }
        (Some("start"), Some(n)) => {
            let Ok(n) = n.parse::<u64>() else {
                return thyra_kernel::kprintln!("usage: core start <1..3>");
            };
            if n == 0 || n as usize >= board::CPUS.len() {
                return thyra_kernel::kprintln!("core {n}: not a secondary on this SoC");
            }
            match thyra_arch_aarch64::psci_cpu_on(mpidr_of(n), n, thyra_arch_aarch64::PsciConduit::Smc) {
                0 => {
                    thyra_kernel::sched::sleep_ms(50);
                    let mask = thyra_arch_aarch64::online_mask();
                    if mask & (1 << n) != 0 {
                        thyra_kernel::kprintln!("core {n}: PSCI ON, reported online");
                    } else {
                        thyra_kernel::kprintln!(
                            "core {n}: PSCI accepted but the core has not reported in"
                        );
                    }
                }
                -4 => thyra_kernel::kprintln!("core {n}: already on"),
                e => thyra_kernel::kprintln!("core {n}: PSCI refused ({e})"),
            }
        }
        _ => thyra_kernel::kprintln!("usage: core [start <1..3>|status]"),
    }
});

/// Proof that a secondary core actually EXECUTES kernel threads: spawn
/// a spinner pinned to one core and report which core the scheduler
/// says it ran on, plus the CPU ticks it accumulated there.
static SPIN: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn spinner() {
    let t0 = thyra_kernel::timer::ticks();
    while thyra_kernel::timer::ticks().wrapping_sub(t0) < 200 {
        core::hint::spin_loop();
    }
}

/// Four unpinned spinners at once: where does the scheduler put them?
/// With one ready list and every idle core scanning it, spreading is
/// supposed to be automatic; this is the evidence.
static SPREAD: [thyra_kernel::task::Task<4096>; 4] =
    [const { thyra_kernel::task::Task::new() }; 4];

fn spread_worker() {
    let t0 = thyra_kernel::timer::ticks();
    while thyra_kernel::timer::ticks().wrapping_sub(t0) < 150 {
        core::hint::spin_loop();
    }
}

thyra_cmd::command!("spread", "run 4 unpinned spinners; report their cores", |_| {
    let mut ids = [None; 4];
    for (i, t) in SPREAD.iter().enumerate() {
        ids[i] = t.spawn("spread", 2, spread_worker).ok();
    }
    thyra_kernel::sched::sleep_ms(100);
    let (entries, spins) = thyra_kernel::sched::lock_stats();
    for (i, id) in ids.iter().enumerate() {
        match id.and_then(thyra_kernel::sched::thread_core) {
            Some(c) => thyra_kernel::kprintln!("  spinner {i}: c{c}"),
            None => thyra_kernel::kprintln!("  spinner {i}: not running"),
        }
    }
    thyra_kernel::kprintln!("  kernel lock: {entries} sections, {spins} had to wait");
    for (i, id) in ids.iter().enumerate() {
        if let Some(id) = id {
            thyra_kernel::sched::join(*id);
            SPREAD[i].release();
        }
    }
});

thyra_cmd::command!("pin", "pin <core>: run a spinner pinned to that core", |args| {
    let Ok(n) = args.trim().parse::<usize>() else {
        return thyra_kernel::kprintln!("usage: pin <0..3>");
    };
    if n >= thyra_kernel::sched::core_count() {
        return thyra_kernel::kprintln!("core {n} is not scheduled by this image");
    }
    match SPIN.spawn("spinner", 2, spinner) {
        Err(e) => thyra_kernel::kprintln!("spawn failed: {e:?}"),
        Ok(id) => {
            thyra_kernel::sched::set_affinity(id, 1 << n);
            // Let it get picked up, then look at where it actually is.
            thyra_kernel::sched::sleep_ms(50);
            match thyra_kernel::sched::thread_core(id) {
                Some(c) => thyra_kernel::kprintln!("spinner is running on c{c}"),
                None => thyra_kernel::kprintln!("spinner has not been picked up yet"),
            }
            thyra_kernel::sched::join(id);
            SPIN.release();
            thyra_kernel::kprintln!("spinner finished");
        }
    }
});

/// An SMP image brings its cores up itself. Runs as a task, so the GIC
/// and timer are live by then (a secondary touches both immediately);
/// `core` is left for stopping and restarting them by hand.
static SMP_UP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn smp_bring_up() {
    for n in 1..thyra_kernel::sched::core_count() as u64 {
        match thyra_arch_aarch64::psci_cpu_on(mpidr_of(n), n, thyra_arch_aarch64::PsciConduit::Smc) {
            0 | -4 => {
                for _ in 0..20 {
                    if thyra_arch_aarch64::online_mask() & (1 << n) != 0 {
                        break;
                    }
                    thyra_kernel::sched::sleep_ms(5);
                }
            }
            e => thyra_kernel::kprintln!("smp: core {n} refused ({e})"),
        }
    }
    let mask = thyra_arch_aarch64::online_mask();
    let online = (0..thyra_kernel::sched::core_count())
        .filter(|c| mask & (1 << c) != 0)
        .count();
    thyra_kernel::kprintln!("smp: {online} of {} cores scheduling", thyra_kernel::sched::core_count());
}

fn platform_tasks() {
    board::register_devices();
    SMP_UP.spawn("smp-up", 1, smp_bring_up).unwrap();
    // SAFETY: once, before any LED or button is bound.
    unsafe { thyra_drivers::rtd16xx::gpio::init(board::GPIO.base) };
    INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
}



#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

/// `go` calls the image as `entry(argc, argv)`, so there is no device
/// tree to inherit; `dtb` is reported as 0.
#[no_mangle]
extern "C" fn kmain(_argc: usize, _argv: usize) -> ! {
    // Name the boot core so `core_id()` can tell the cores apart.
    thyra_arch_aarch64::register_boot_core();
    // DRAM bank 0 is 0x0004_0000..0x7fff_ffff; map the low 2 GiB Normal
    // so LDXR/STXR work, the rest Device. Must precede any atomic.
    thyra_arch_aarch64::init_mmu(0, 0x8000_0000);
    thyra_arch_aarch64::init_cpu();
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "aarch64",
        platform: board::BOARD,
        dtb: 0,
        irq_init,
        sync_code: thyra_arch_aarch64::sync_code,
        idle: thyra_arch_aarch64::wait_for_interrupt,
        park: thyra_arch_aarch64::park,
        reboot: thyra_arch_aarch64::reboot,
        preemptive: true,
        measure_cpu_hz: thyra_arch_aarch64::measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: 0,
        irq_register: thyra_arch_aarch64::irq_register,
        ipc_notify: None,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 4,
        sched_api: thyra_arch_aarch64::SCHED_API,
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_aarch64::park()
}
