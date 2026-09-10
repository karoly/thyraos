//! ThyraOS on QEMU `virt`, aarch64.
//!
//! Run: `cargo xtask run aarch64`

#![no_std]
#![no_main]

use thyra_drivers::pl011::Pl011;
use thyra_kernel::BootInfo;

use board_current as board;

static UART: Pl011 = unsafe { Pl011::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    UART.write_byte(b);
}

fn irq_init() {
    thyra_arch_aarch64::init_irqs_and_timer(board::GICD.base, board::GICC.base);
    thyra_arch_aarch64::init_ipi();
}

// Which application provides the tasks (see [features] in Cargo.toml).
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;

// Pull in the file and device userland: its commands and tasks
// self-register through linker sections, which the linker keeps only
// if the crate is referenced. This machine has no storage, so what it
// mounts at `/` is the read-only volume its tree declares and this
// build links in.
#[used]
static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

#[no_mangle]
extern "C" fn kmain(dtb: usize) -> ! {
    // Own the translation regime rather than inheriting the previous
    // stage's: LDXR/STXR need Normal memory, and with the MMU off ARMv8
    // treats everything as Device.
    thyra_arch_aarch64::init_mmu(board::MEMORIES[0].base, board::MEMORIES[0].len);
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "aarch64",
        platform: board::BOARD,
        dtb,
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

// Poll the UART RX into the kernel's stdin at tick rate, because QEMU virt
// keyboard input without needing GIC/PLIC wiring yet.
static INPUT_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        while let Some(b) = UART.read_byte() {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep(2);
    }
}

/// SMP bring-up, same shape as the T3's: PSCI CPU_ON per secondary,
/// from a task so the GIC and timer are live when they report in. QEMU
/// virt numbers its cores MPIDR 0..3 at affinity 0 and serves PSCI over
/// `hvc` (the kernel boots at EL1 with no EL3). Launched with fewer
/// CPUs than the tree declares, the missing ones are refused by PSCI
/// and reported, exactly like a firmware-held core on silicon.
static SMP_UP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn smp_bring_up() {
    use thyra_arch_aarch64::{online_mask, psci_cpu_on, PsciConduit};
    for n in 1..thyra_kernel::sched::core_count() as u64 {
        match psci_cpu_on(n, n, PsciConduit::Hvc) {
            0 | -4 => {
                for _ in 0..20 {
                    if online_mask() & (1 << n) != 0 {
                        break;
                    }
                    thyra_kernel::sched::sleep_ms(5);
                }
            }
            e => thyra_kernel::kprintln!("smp: core {n} refused ({e})"),
        }
    }
    let mask = online_mask();
    let online = (0..thyra_kernel::sched::core_count())
        .filter(|c| mask & (1 << c) != 0)
        .count();
    thyra_kernel::kprintln!("smp: {online} of {} cores scheduling", thyra_kernel::sched::core_count());
}

fn platform_tasks() {
    board::register_devices();
    SMP_UP.spawn("smp-up", 1, smp_bring_up).unwrap();
    INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
}



#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_aarch64::park()
}
