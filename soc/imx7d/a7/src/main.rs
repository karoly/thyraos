//! ThyraOS on the i.MX7D's Cortex-A7 pair (32-bit ARMv7-A), on
//! whichever board the build selects (`bsp/<board>`, the crate's board
//! feature).
//!
//! Chainloaded by U-Boot: `loady 0x80800000` then `go`. The bootloader
//! leaves UART5 configured (it is its own console), so we inherit a
//! working serial line and take over the vector table and timer.
//!
//! Run: `cargo xtask run pico` builds the image and streams it over the
//! console via Y-modem, the same path as the Duo S.

#![no_std]
#![no_main]

// One module per thing the board has, so this file stays the board
// itself: boot, console, the translation tables and the vector table.
mod devices;
mod m4;
mod net;
mod smp;

use board_current as board;
use crate::devices::CAAM;
use crate::m4::{m4_pump, m4_stop, mu_init, ring_m4, M4_PUMP, M4_RING};
use crate::net::WIFI;
use crate::smp::{smp_bring_up, SMP_UP};
use thyra_drivers::imx7::uart::ImxUart;
use thyra_hal::{SerialRx, SerialTx};
use thyra_kernel::BootInfo;

// Pull thyra-platform in: its commands and tasks self-register through
// linker sections, which the linker keeps only if the crate is
// referenced. This kernel drives no storage, so what it mounts at `/`
// is the read-only volume its tree declares and this build links in.
#[used]
static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;

static mut UART: ImxUart = unsafe { ImxUart::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    // SAFETY: the kernel console serialises writers; the driver is
    // stateless MMIO.
    unsafe { (*core::ptr::addr_of_mut!(UART)).write_byte(b) }
}

static INPUT_PUMP: thyra_kernel::task::Task<8192> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        // SAFETY: only reader of the RX side.
        while let Some(b) = unsafe { (*core::ptr::addr_of_mut!(UART)).read_byte() } {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep(2);
    }
}

fn platform_tasks() {
    // DDR survives our reset, and so does a previously started M4: it
    // would keep pushing into a ring whose indices this boot knows
    // nothing about, and the pump would forward stale DDR forever (a
    // console flood, seen on silicon). The A7 owns the M4's lifecycle,
    // so a fresh A7 means a held M4 and a fresh ring; `core start`
    // brings it up matched with THIS image. Same lesson as the DISCO's
    // shared-SRAM flag zeroing.
    m4_stop();
    M4_RING.reset(thyra_arch_armv7a::dcache_clean);

    // Bring the entropy source up once, so hardware randomness is ready
    // when WiFi needs a nonce (and when `cat /dev/rng0` draws from it).
    if !CAAM.init() {
        thyra_kernel::kprintln!("caam: no entropy (a nonce will use the fallback)");
    }

    // The IP stack runs on the WiFi module once it is joined.
    thyra_platform::attach_wifi(&WIFI);

    // An SMP image brings its own cores up. As a task, because a
    // secondary touches the GIC and the timer the moment it lands and
    // neither is live until after `platform_tasks` returns.
    SMP_UP.spawn("smp-up", 1, smp_bring_up).unwrap();

    INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
    M4_PUMP.spawn("m4-pump", 3, m4_pump).unwrap();

    // Everything this board publishes: the console, the eMMC, the
    // entropy source, both links and the power management chip. `ls
    // /dev` lists them and `cat /dev/<name>` reads one; `devices.rs`
    // says what each is. See ADR 0003.
    devices::register();
    board::register_devices();
}

// What the core is really translating through. `kmain` builds the
// table; this reports what the hardware has, which is a different
// question and the only one worth asking.
thyra_cmd::command!("mmu", "mmu: the translation tables this core runs on", |_| {
    use thyra_arch_armv7a::mmu;

    let (ttbr0, on, lpae) = mmu::live();
    thyra_kernel::kprintln!(
        "MMU {}, {} descriptors, TTBR0 {ttbr0:#010x}, table {}",
        if on { "on" } else { "OFF" },
        if lpae { "long" } else { "short" },
        if mmu::owned() { "ours" } else { "inherited" },
    );
    // Ask the hardware what the code we are running is mapped as, not
    // what any of this believes it should be.
    let here = mmu_probe_addr();
    match mmu::descriptor_for(here) {
        None => thyra_kernel::kprintln!("  no mapping to report with the MMU off"),
        Some(d) => thyra_kernel::kprintln!(
            "  block for {here:#010x}: {d:#018x}, {}, {}",
            mmu::attr_name(d),
            if mmu::is_shareable(d) {
                "SHAREABLE (two cores can share it)"
            } else {
                "non-shareable (a second core could not see these writes)"
            },
        ),
    }
    // The window the M4 is spoken to through: it has no cache, so
    // anything left in ours is a message it never receives.
    match mmu::descriptor_for(board::SHARED_ADDR) {
        None => thyra_kernel::kprintln!("  no mapping for the shared window"),
        Some(d) => thyra_kernel::kprintln!(
            "  shared window {:#010x}: {d:#018x}, {}",
            board::SHARED_ADDR,
            mmu::attr_name(d),
        ),
    }
});

/// An address in the kernel's own DRAM, to ask the mapping about.
fn mmu_probe_addr() -> usize {
    core::ptr::addr_of!(UART) as usize
}

fn irq_init() {
    thyra_arch_armv7a::init_irqs_and_timer(board::GICD.base, board::GICC.base);
    thyra_arch_armv7a::init_ipi();
    // The doorbell, before the M4 is released: it comes up expecting to
    // be able to ring, and a ring into a block whose clock is off goes
    // nowhere.
    mu_init();
}

/// Reset the SoC. The i.MX7 has no architectural reset, so drive WDOG1's
/// software-reset path: clearing `WCR.SRS` (bit 4) asserts the system
/// reset immediately. `WCR` is a 16-bit register; a 32-bit write does
/// not take. This lands back in U-Boot, which will autoboot Linux; use
/// `cargo xtask run pico` to get ThyraOS back.
fn reboot() -> ! {
    const WCR: usize = 0x00; // watchdog control register
    const WCR_WDE: u16 = 1 << 2; // watchdog enable
    unsafe {
        core::ptr::write_volatile((board::WDOG1.base + WCR) as *mut u16, WCR_WDE);
    }
    thyra_arch_armv7a::park()
}

#[cfg(feature = "board-app")]
use thyra_board_pico::spawn_all;
#[cfg(all(feature = "examples", not(feature = "board-app")))]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "examples", feature = "board-app")))]
compile_error!("build through `cargo xtask`");

#[no_mangle]
extern "C" fn kmain(dtb: usize) -> ! {
    // U-Boot hands off with the D-cache DISABLED (SCTLR.C clear; every
    // memory access measured 805 cycles flat, cached now 166): turning
    // I+D on under the inherited tables is a 4.2x context switch and
    // 4.3x throughput win, measured by the suite.
    thyra_arch_armv7a::enable_caches();
    thyra_arch_armv7a::init_cpu();
    thyra_kernel::console::register(putc);
    own_translation_tables();
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "armv7a",
        platform: board::BOARD,
        // U-Boot's `go` passes no tree (boot.s sends 0); the board's
        // own compiled tree fills in so /dt is never empty.
        dtb: if dtb != 0 { dtb } else { board::DTB.as_ptr() as usize },
        irq_init,
        sync_code: thyra_arch_armv7a::sync_code,
        idle: thyra_arch_armv7a::wait_for_interrupt,
        park: thyra_arch_armv7a::park,
        reboot,
        preemptive: true,
        measure_cpu_hz: thyra_arch_armv7a::measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: board::M4_IPC_ADDR,
        irq_register: thyra_arch_armv7a::irq_register,
        ipc_notify: Some(ring_m4),
        app_tasks: spawn_all,
        platform_tasks,
        cores: 2,
        sched_api: thyra_arch_armv7a::SCHED_API,
    })
}

/// Replace the bootloader's translation tables with our own, before
/// the kernel puts a thread stack or a lock anywhere.
///
/// U-Boot leaves a mapping behind and this port used to keep it. That
/// only ever worked by luck: its DRAM is Normal **non-shareable**, the
/// one attribute under which two cores cannot share memory, so nothing
/// above it could become SMP. It has to happen this early because the
/// attributes of every byte the scheduler is about to touch are what
/// change; doing it later means changing them underneath live data.
///
/// The switch is identity-to-identity and was proven on this board
/// before it moved into boot. If it ever does go wrong, the symptom is
/// a board that prints nothing after U-Boot's `go`, and `mmu` is how to
/// ask what actually happened once it does boot.
fn own_translation_tables() {
    // The one region that becomes Normal memory. Everything else in the
    // 32-bit space becomes Device, which is the safe default: treating
    // RAM as Device only makes it slow, while treating a peripheral as
    // Normal lets the core cache, reorder and speculate against it.
    let Some(dram) = board::MEMORIES.iter().find(|m| m.kind == thyra_hal::dt::MemKind::Dram)
    else {
        // Nothing to map as Normal, so nothing to gain and a working
        // inherited map to lose.
        thyra_kernel::kprintln!("mmu: this board declares no DRAM; keeping the inherited tables");
        return;
    };
    // SAFETY: the boot core, with interrupts still masked, before any
    // secondary exists and before the scheduler runs.
    unsafe {
        thyra_arch_armv7a::mmu::take_over(
            dram.base,
            dram.len,
            Some((board::SHARED_ADDR, board::SHARED_LEN)),
        )
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_armv7a::park()
}
