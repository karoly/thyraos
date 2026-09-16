//! ThyraOS on the NXP MCXN947's Cortex-M33 core 0, on whichever
//! board the build selects (`bsp/<board>`, the crate's board feature).
//!
//! Console: an LP_FLEXCOMM LPUART on the board's `CONSOLE` pins at
//! 115200 8N1, clocked from the 12 MHz FRO so it is right whatever
//! the core runs on. The core itself comes off the boot ROM
//! on that same 12 MHz FRO and goes to 48 MHz on FRO_HF, NXP's own
//! setting for this board at the reset voltages; the selectors are
//! read before and after, and the tick is armed from what they say.
//!
//! Run: `cargo xtask run mcxn` (flashes via probe-rs over the on-board
//! MCU-Link, which speaks CMSIS-DAP).

#![no_std]
#![no_main]

mod devices;
#[cfg(feature = "npu-nxp")]
mod neutron;
mod peer;

use core::sync::atomic::{AtomicU32, Ordering};

use board_current as board;
use thyra_drivers::mcxn::{ctimer, freqme, lpuart::Lpuart, port, syscon};
use thyra_hal::{SerialRx, SerialTx};
use thyra_kernel::BootInfo;

const BAUD: u32 = 115_200;
/// The console's LP_FLEXCOMM index, from the board's console node.
const CONSOLE_FLEXCOMM: usize = syscon::flexcomm_index(board::CONSOLE.mmio.base);

/// What the core is actually clocked at, read from the selectors at
/// boot; the tree's figure is only the fallback.
static CPU_HZ: AtomicU32 = AtomicU32::new(board::CPU_HZ);

static mut UART: Lpuart = unsafe { Lpuart::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    // SAFETY: single console writer discipline is upheld by the kernel's
    // console lock; the driver itself is stateless MMIO.
    unsafe { (*core::ptr::addr_of_mut!(UART)).write_byte(b) }
}

fn console_init() {
    syscon::enable(syscon::flexcomm(CONSOLE_FLEXCOMM));
    syscon::flexcomm_clock(CONSOLE_FLEXCOMM, syscon::FlexcommClock::Fro12M);
    port::function(board::CONSOLE_RX.port, board::CONSOLE_RX.pin, board::CONSOLE_RX.af);
    unsafe { (*core::ptr::addr_of_mut!(UART)).init(board::CONSOLE.mmio.clock_hz, BAUD) };
    // TX pin last, so the line idles clean before the block drives it.
    port::function(board::CONSOLE_TX.port, board::CONSOLE_TX.pin, board::CONSOLE_TX.af);
}

fn lpuart_rx_irq() {
    // SAFETY: the ISR is the only reader of the RX side.
    while let Some(b) = unsafe { (*core::ptr::addr_of_mut!(UART)).read_byte() } {
        thyra_kernel::console::stdin_push(b);
    }
}

fn platform_tasks() {
    devices::register();
    board::register_devices();
    // The shared area first, so the pump never reads whatever the ring's
    // RAM held before; then the pump; then core 1 is released into it.
    peer::shared_init(CPU_HZ.load(Ordering::Relaxed));
    peer::LOG_PUMP.spawn("log-pump", 3, peer::log_pump).unwrap();
    peer::start();
}

/// The core clock as the frequency meter sees it against the crystal.
/// Zero until the crystal runs.
fn measure_cpu_hz() -> u32 {
    if !syscon::crystal_ready() {
        return 0;
    }
    freqme::measure(freqme::Source::CpuAhb, freqme::Source::Crystal, board::XTAL_HZ, 16).unwrap_or(0)
}

/// Take the core from the ROM's 12 MHz FRO to 150 MHz on PLL0, or to
/// FRO_HF's 48 MHz if the PLL sequence fails, and store what the
/// selectors then say. Any failure leaves the core on a working clock.
fn clocks_up() {
    let crystal = syscon::crystal_start(board::XTAL_HZ);
    let pll = syscon::run_on_pll0_150();
    let fro = if pll.is_none() { syscon::run_on_fro_hf_48() } else { None };
    if let Some(hz) = syscon::cpu_hz() {
        CPU_HZ.store(hz, Ordering::Relaxed);
    }
    // The crystal is the truth and the FROs are trimmed to about a
    // percent: the tick is armed from the measurement when there is
    // one and it agrees with the selectors to 5 %, so `uptime` keeps
    // wall-clock time whatever the FRO_HF happens to be today.
    let measured = measure_cpu_hz();
    let decoded = CPU_HZ.load(Ordering::Relaxed);
    if measured != 0 && measured.abs_diff(decoded) < decoded / 20 {
        CPU_HZ.store(measured, Ordering::Relaxed);
    }
    thyra_kernel::kprintln!(
        "clocks: cpu {} MHz from the selectors (SCG SCS {}, AHBCLKDIV {}, RWSC {}), measured {}.{:03} MHz against the {} MHz crystal{}{}",
        CPU_HZ.load(Ordering::Relaxed) / 1_000_000,
        syscon::main_select(),
        syscon::ahb_div(),
        syscon::flash_wait_states_now(),
        measured / 1_000_000,
        (measured % 1_000_000) / 1_000,
        board::XTAL_HZ / 1_000_000,
        if crystal { "" } else { " (crystal not ready)" },
        match (pll, fro) {
            (Some(_), _) => "",
            (None, Some(_)) => " (PLL0 bring-up failed, FRO_HF)",
            (None, None) => " (PLL0 and FRO_HF bring-up failed, boot clock)",
        }
    );
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(CPU_HZ.load(Ordering::Relaxed));
    // SAFETY: console UART is initialized by now.
    unsafe { (*core::ptr::addr_of_mut!(UART)).enable_rx_interrupt() };
    thyra_kernel::irq::register(board::CONSOLE_IRQ as usize, lpuart_rx_irq);
    thyra_kernel::irq::register(peer::MAILBOX_IRQ, peer::doorbell_irq);
}

#[cfg(feature = "board-app")]
use thyra_board_mcxn::spawn_all;
#[cfg(all(feature = "examples", not(feature = "board-app")))]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "examples", feature = "board-app")))]
compile_error!("build through `cargo xtask`");

#[no_mangle]
extern "C" fn kmain() -> ! {
    // Before the kernel's first byte-sized store to RAM: RAMA and
    // RAMX lose byte writes while the ROM's clock gating and ECC are
    // both on (see `syscon::sram_gating_off`). The startup code's
    // .data and .bss loops are word stores and are safe before this.
    // The console first of all, so that anything that faults in the
    // steps below reports itself instead of parking in silence; it
    // touches only word-sized state in RAM and the UART, which are
    // safe before the SRAM gating is dealt with.
    console_init();
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    let gating_before = syscon::sram_gating_off();
    let sram_gates_were_off = syscon::sram_clocks_on();
    thyra_kernel::kprintln!("boot: sram gating off, cpu init");
    thyra_arch_armv7em::init_cpu(0x0000_0000);
    // The clock the ROM handed over on, decoded from its own selectors
    // rather than assumed, and then raised: the tick is armed from
    // what the selectors say afterwards.
    let (osr, sbr) = unsafe { (*core::ptr::addr_of_mut!(UART)).divisors() };
    thyra_kernel::kprintln!(
        "clocks: boot ROM left cpu at {} MHz (SCG SCS {}, AHBCLKDIV {}, FRO_HF {} MHz); console OSR {osr} SBR {sbr}",
        syscon::cpu_hz().unwrap_or(0) / 1_000_000,
        syscon::main_select(),
        syscon::ahb_div(),
        syscon::fro_hf_hz() / 1_000_000
    );
    clocks_up();
    // The microsecond timebase, from FRO12M: exact by the divider.
    let tick = ctimer::micros_init();
    if tick != 1_000_000 {
        thyra_kernel::kprintln!("timer0: tick is {tick} Hz, not 1 MHz");
    }
    let (gating, ecc) = syscon::sram_config();
    thyra_kernel::kprintln!(
        "sram: ECC_ENABLE_CTRL {ecc:#x}, AUTOCLKGATEOVERRIDEC {gating_before:#010x} at hand-over, now {gating:#010x} (RAMA and RAMX gating off); block clocks off at hand-over {sram_gates_were_off:#05x}, now all on"
    );
    thyra_kernel::main(&BootInfo {
        arch: "armv8m",
        platform: board::BOARD,
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        idle: thyra_arch_armv7em::wait_for_interrupt,
        park: thyra_arch_armv7em::park,
        reboot: thyra_arch_armv7em::reboot,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: peer::SHARED_IPC,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: Some(peer::ring_core1),
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv7em::SCHED_API,
    })
}

/// The last panic's location, for a debugger when the console is gone:
/// magic 0xBAD0_0001, line, column, the file name's address and length.
#[export_name = "_thyra_last_panic"]
static mut LAST_PANIC: [u32; 5] = [0; 5];

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    if let Some(loc) = info.location() {
        // SAFETY: written once, on the way to parking the core.
        unsafe {
            let rec = core::ptr::addr_of_mut!(LAST_PANIC) as *mut u32;
            rec.write_volatile(0xBAD0_0001);
            rec.add(1).write_volatile(loc.line());
            rec.add(2).write_volatile(loc.column());
            rec.add(3).write_volatile(loc.file().as_ptr() as u32);
            rec.add(4).write_volatile(loc.file().len() as u32);
        }
    }
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_armv7em::park()
}
