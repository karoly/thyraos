//! ThyraOS on the MCXN947's second Cortex-M33 (core 1, cluster 1).
//!
//! An independent kernel instance from its own flash region, released
//! by core 0 through `CPBOOT` and `CPUCTRL` once the shared area is
//! set up, the way the LPC55S69's pair works. It has no console of
//! its own: bytes go into the shared SRAMX ring and core 0's log pump
//! forwards them to the real console. Boot is two waits, the ring's
//! magic (core 0 has set the shared memory up) and then the boot gate
//! (core 0 says run). The doorbell each way is the mailbox: core 0
//! rings this core through mailbox 0, this core rings core 0 through
//! mailbox 1, both on NVIC line 54 (`MAILBOX_IRQn` in the header, one
//! line per core).
//!
//! NXP builds this core soft-float and without the DSP extension
//! (`-mfloat-abi=soft`, `cortex-m33+nodsp` in its core 1 flags), and
//! the image is built for the soft-float ABI like core 0's, so nothing
//! here needs an FPU; the stack guard is MSPLIM as on core 0. RAMA and
//! RAMX gating is SYSCON-wide and core 0 switched it off before this
//! core was released.

#![no_std]
#![no_main]

use board_current as board;
use thyra_kernel::ipc::ByteRing;
use thyra_kernel::BootInfo;

const LOG_RING: usize = board::SHARED_SRAM.base + board::LOG_RING_OFF;
const SHARED_IPC: usize = board::SHARED_SRAM.base + board::APP_IPC_OFF;
/// Core 0 publishes the main clock here before releasing the gate; it
/// owns the clock tree.
const HZ_SLOT: usize = SHARED_IPC + 0x1000;
const CORE_GATE: usize = SHARED_IPC + board::CORE_GATE_OFF;
/// Boot breadcrumb for cross-core debugging: each stage stamps this
/// slot (0x1010 is unused in the app-IPC layout) and core 0 reads it
/// with `peek`.
const BOOT_MARK: usize = SHARED_IPC + 0x1010;

fn mark(v: u32) {
    unsafe { core::ptr::write_volatile(BOOT_MARK as *mut u32, v) }
}
/// This image's vector table, where CPBOOT points.
const VECTOR_BASE: usize = board::CORE1_IMAGE_ADDR;

const MAILBOX: usize = 0x400B_2000;
/// Core 1's own request register's clear (`MBOXIRQ[1].IRQCLR`).
const IRQ1CLR: usize = MAILBOX + 0x018;
/// The set register of core 0's request register (`MBOXIRQ[0].IRQSET`).
const IRQ0SET: usize = MAILBOX + 0x004;
const MAILBOX_IRQ: usize = 54;

fn cpu_hz() -> u32 {
    let v = unsafe { core::ptr::read_volatile(HZ_SLOT as *const u32) };
    if (1_000_000..=200_000_000).contains(&v) {
        v
    } else {
        board::CPU_HZ
    }
}

fn ring() -> &'static ByteRing {
    unsafe { ByteRing::at(LOG_RING) }
}

fn putc(b: u8) {
    ring().push(b);
}

fn ring_core0() {
    unsafe { core::ptr::write_volatile(IRQ0SET as *mut u32, 1) }
}

fn doorbell_irq() {
    unsafe { core::ptr::write_volatile(IRQ1CLR as *mut u32, 0xFFFF_FFFF) }
    thyra_kernel::ipc::doorbell_isr();
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(cpu_hz());
    thyra_drivers::mcxn::syscon::enable(thyra_drivers::mcxn::syscon::MAILBOX);
    thyra_arch_armv7em::irq_register(MAILBOX_IRQ, doorbell_irq);
}

/// The same measurement core 0 makes: the core clock against the
/// 24 MHz crystal through the frequency meter. The meter is one block
/// for both cores; a measurement is a few milliseconds once in a
/// while, and the two cores' uses of it have not collided in practice.
/// Core 0 brought the crystal up before this core was released.
fn measure_cpu_hz() -> u32 {
    use thyra_drivers::mcxn::{freqme, syscon};
    if !syscon::crystal_ready() {
        return 0;
    }
    freqme::measure(freqme::Source::CpuAhb, freqme::Source::Crystal, board::XTAL_HZ, 16).unwrap_or(0)
}

#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(feature = "examples"))]
compile_error!("build through `cargo xtask`");

fn restart() -> ! {
    thyra_arch_armv7em::restart(VECTOR_BASE)
}

/// Boot-time proof that the scheduler and SysTick run on this core.
static HEARTBEAT: thyra_kernel::task::Task<2048> = thyra_kernel::task::Task::new();

fn heartbeat() {
    let t0 = thyra_kernel::timer::ticks();
    thyra_kernel::sched::sleep_ms(500);
    let dt = thyra_kernel::timer::ticks().wrapping_sub(t0);
    thyra_kernel::kprintln!("core1: alive (slept 500 ms = {dt} ticks)");
}

fn platform_tasks() {
    // The peer side of the management plane (rshell, ctl, the prime
    // worker) lives in the platform crate and registers itself through
    // linker sections; this reference is what makes the linker keep
    // its object. See `thyra_platform::anchor`.
    thyra_platform::anchor();
    HEARTBEAT.spawn("heartbeat", 1, heartbeat).unwrap();
}

#[no_mangle]
extern "C" fn kmain() -> ! {
    mark(1); // startup (.bss/.data) done, kmain entered
    thyra_arch_armv7em::init_cpu(VECTOR_BASE);
    mark(2);
    while !ring().ready() {}
    mark(3);
    while unsafe { core::ptr::read_volatile(CORE_GATE as *const u32) } != board::CORE_GATE_RUN {
        core::hint::spin_loop();
    }
    mark(4);
    thyra_kernel::console::register(putc);
    mark(5); // next stop: kernel main (its lines follow via the ring)
    thyra_kernel::main(&BootInfo {
        arch: "armv8m",
        platform: "frdm-mcxn947/core1",
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        idle: thyra_arch_armv7em::wait_for_interrupt,
        park: thyra_arch_armv7em::park,
        reboot: restart,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 1,
        cluster_id: 1,
        shared_ipc: SHARED_IPC,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: Some(ring_core0),
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv7em::SCHED_API,
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC (core1): {info}");
    thyra_arch_armv7em::park()
}
