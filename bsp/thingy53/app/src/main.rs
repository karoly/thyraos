//! ThyraOS on the Nordic Thingy:53 (nRF5340 application core,
//! Cortex-M33 running Secure, network core held in reset).
//!
//! Console: RTT. The board's debug header carries SWD only, so the
//! kernel log rides a RAM ring the probe reads behind the CPU's back,
//! and shell keystrokes arrive the same way. No UART, no pins, no
//! clocks: the console works from the first instruction after
//! `rtt::init`.
//!
//! Clock: the reset default, HFCLK128M through the divide-by-two, so
//! 64 MHz. SysTick runs from the CPU clock.
//!
//! Run: `cargo xtask run thingy --example shell` (flashes over the
//! J-Link), then attach an RTT client for the console.

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::rtt;
use thyra_kernel::ipc::ByteRing;
use thyra_kernel::BootInfo;

fn putc(b: u8) {
    rtt::putc(b);
}

const LOG_RING: usize = board::SHARED_RING.base + board::LOG_RING_OFF;

/// Release the network core: mark its external-domain bus transactions
/// Secure (so it reaches the shared ring in our RAM) and clear the
/// force-off latch. SPU EXTDOMAIN[0].PERM.SECATTR = Secure (bit 4);
/// RESET.NETWORK.FORCEOFF at 0x5000_5614.
fn release_net_core() {
    const SPU_EXTDOMAIN0_PERM: usize = 0x5000_3440;
    const RESET_NETWORK_FORCEOFF: usize = 0x5000_5614;
    unsafe {
        core::ptr::write_volatile(SPU_EXTDOMAIN0_PERM as *mut u32, 1 << 4);
        core::ptr::write_volatile(RESET_NETWORK_FORCEOFF as *mut u32, 0);
    }
}

/// Set up the nRF21540 front-end module: select the on-board antenna
/// (ANT_SEL high) and default gain (MODE low). ANT_SEL is the one
/// that matters: with it low the transmit is routed to the terminated
/// port and nothing radiates, even though the RADIO is transmitting
/// and the receiver still hears nearby traffic by coupling (which
/// cost a long hunt to find). The FEM has no power-down GPIO here; it
/// is hardware enabled. The app core owns these two GPIOs and the
/// levels latch, so this runs once at boot.
fn fem_setup() {
    use thyra_drivers::nrf53::gpio::Pin;
    use thyra_hal::OutputPin;
    // Static, low-current mux settings stay with this core.
    let mut ant_sel = Pin::from_ref(board::FEM_ANT_SEL).into_output();
    let mut mode = Pin::from_ref(board::FEM_MODE).into_output();
    mode.set_low();
    ant_sel.set_high();

    // TX_EN and RX_EN belong to the radio, so hand both pins to the
    // network core (PIN_CNF.MCUSEL) and let it key the amplifier
    // around each transmit and the LNA around each receive window.
    // Holding the PA on continuously is what a battery-powered board
    // cannot afford; it must be pulsed.
    hand_pin_to_net(board::FEM_TX_EN);
    hand_pin_to_net(board::FEM_RX_EN);
}

/// Reassign one GPIO to the network core, configured as a driven
/// output with the input buffer off.
fn hand_pin_to_net(p: thyra_hal::dt::PinRef) {
    const P0_PIN_CNF: usize = 0x5084_2500 + 0x200;
    const P1_PIN_CNF: usize = 0x5084_2800 + 0x200;
    const DIR_OUTPUT: u32 = 1;
    const INPUT_DISCONNECT: u32 = 1 << 1;
    const MCUSEL_NETWORK: u32 = 1 << 28;
    let bank = if p.port == 0 { P0_PIN_CNF } else { P1_PIN_CNF };
    unsafe {
        core::ptr::write_volatile(
            (bank + 4 * p.pin as usize) as *mut u32,
            DIR_OUTPUT | INPUT_DISCONNECT | MCUSEL_NETWORK,
        );
    }
}

/// Forward the network core's log ring to the console, like the DISCO's
/// M7 pumps the M4. Complete lines keep the two cores' output legible.
static LOG_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn log_pump() {
    let ring = unsafe { ByteRing::at(LOG_RING) };
    loop {
        while let Some(b) = ring.pop() {
            putc(b);
        }
        thyra_kernel::sched::sleep_ms(5);
    }
}

/// Battery gauge: sample BAT_MEAS (P0.06 = SAADC AIN2) through the
/// board's 1.5 M / 180 k divider, gated by BAT_MEAS_ENABLE (P0.16) so
/// the divider only drains the cell while measuring. The reading goes
/// to the network core as one mailbox word in the shared region
/// (tag | percent | millivolts); the GATT Battery Service serves it.
static BATTERY: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

/// Open-circuit voltage to remaining-charge map for a LiPo cell,
/// interpolated linearly between the points.
const BATT_CURVE: [(u32, u32); 8] = [
    (4180, 100),
    (4050, 90),
    (3950, 80),
    (3860, 60),
    (3790, 40),
    (3720, 20),
    (3600, 10),
    (3300, 0),
];

fn batt_percent(mv: u32) -> u32 {
    if mv >= BATT_CURVE[0].0 {
        return 100;
    }
    for w in BATT_CURVE.windows(2) {
        let ((hi_mv, hi_pct), (lo_mv, lo_pct)) = (w[0], w[1]);
        if mv >= lo_mv {
            return lo_pct + (hi_pct - lo_pct) * (mv - lo_mv) / (hi_mv - lo_mv);
        }
    }
    0
}

fn battery_gauge() {
    use thyra_drivers::nrf53::gpio::Pin;
    use thyra_drivers::nrf53::saadc::Saadc;
    use thyra_hal::OutputPin;
    const AIN_BAT_MEAS: u8 = 2; // P0.06
    let adc = Saadc::up(&board::SAADC);
    let mut enable = Pin::from_ref(board::BAT_MEAS_EN).into_output();
    let mailbox = (board::SHARED_RING.base + board::BATT_MAILBOX_OFF) as *mut u32;
    let mut logged = false;
    loop {
        enable.set_high();
        // Let the divider settle: it is megohm-class into the pin's
        // sampling network.
        thyra_kernel::sched::sleep_ms(5);
        let pin_mv = adc.sample_mv(AIN_BAT_MEAS);
        enable.set_low();
        // Divider: pin sees 180/(1500+180) of the cell.
        let batt_mv = pin_mv * 1680 / 180;
        let pct = batt_percent(batt_mv);
        unsafe {
            core::ptr::write_volatile(mailbox, 0xB1 << 24 | pct << 16 | (batt_mv & 0xFFFF));
        }
        if !logged {
            logged = true;
            thyra_kernel::kprintln!("battery: {batt_mv} mV, {pct}% (gauge running)");
        }
        thyra_kernel::sched::sleep_ms(10_000);
    }
}

/// Shell keystrokes arrive via the RTT down buffer; nothing
/// interrupts on it, so a task pumps it into stdin.
static RTT_IN: thyra_kernel::task::Task<2048> = thyra_kernel::task::Task::new();

fn rtt_in_pump() {
    loop {
        while let Some(b) = rtt::try_read() {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep_ms(10);
    }
}

fn platform_tasks() {
    RTT_IN.spawn("rtt-in", 3, rtt_in_pump).unwrap();
    LOG_PUMP.spawn("log-pump", 3, log_pump).unwrap();
    BATTERY.spawn("battery", 4, battery_gauge).unwrap();
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(board::CPU_HZ);
}

/// No independent reference to measure the core clock against yet;
/// zero means "not measured" (lscore prints a dash).
fn measure_cpu_hz() -> u32 {
    0
}

fn no_notify() {}

#[cfg(feature = "application")]
use application::spawn_all;
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "application", feature = "examples")))]
compile_error!("build through `cargo xtask` (or enable the `application` feature)");

#[no_mangle]
extern "C" fn kmain() -> ! {
    thyra_arch_armv7em::init_cpu(0x0000_0000);
    rtt::init();
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::kprintln!("clocks: cpu {} MHz (reset tree), console RTT", board::CPU_HZ / 1_000_000);
    // Bring the shared log ring up (consumer side) and release the
    // network core into it. Enable the RF front-end first, so the very
    // first advertisement the net core sends actually reaches the air.
    fem_setup();
    unsafe { ByteRing::at(LOG_RING).reset() };
    // The battery mailbox is plain uninitialized RAM until the gauge's
    // first sample; clear it so the net core cannot mistake stale bits
    // for a reading.
    unsafe {
        core::ptr::write_volatile((board::SHARED_RING.base + board::BATT_MAILBOX_OFF) as *mut u32, 0)
    };
    release_net_core();
    thyra_kernel::kprintln!("net core released (radio core, cluster 1), FEM in TX mode");
    thyra_kernel::main(&BootInfo {
        arch: "armv8m",
        platform: "thingy53",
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
        shared_ipc: 0,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: no_notify,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv7em::SCHED_API,
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_armv7em::park()
}
