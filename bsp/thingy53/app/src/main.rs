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

mod devices;

use board_current as board;
use thyra_drivers::rtt;
use thyra_kernel::ipc::ByteRing;
use thyra_kernel::BootInfo;

fn putc(b: u8) {
    rtt::putc(b);
}

const LOG_RING: usize = board::SHARED_SRAM.base + board::LOG_RING_OFF;

/// Switch the main and radio supplies from their LDO reset default to
/// the on-board DC/DC converters (REGULATORS.VREGMAIN/VREGRADIO
/// DCDCEN): markedly better efficiency at radio-sized currents, and
/// what this board's stock firmware runs. The buck inductors are on
/// the board. (Once suspected of the standalone lockups; disproven,
/// see the idle comment, but kept for the efficiency.)
fn dcdc_enable() {
    const VREGMAIN_DCDCEN: usize = 0x5000_4704;
    const VREGRADIO_DCDCEN: usize = 0x5000_4904;
    unsafe {
        core::ptr::write_volatile(VREGMAIN_DCDCEN as *mut u32, 1);
        core::ptr::write_volatile(VREGRADIO_DCDCEN as *mut u32, 1);
    }
}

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
    let mailbox = (board::SHARED_SRAM.base + board::BATT_MAILBOX_OFF) as *mut u32;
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
        thyra_kernel::kprintln!("battery: {batt_mv} mV, {pct}%");
    }
}

/// Silent liveness breadcrumb: a RAM counter in the shared region,
/// bumped every 100 ms. Post-mortem (a probe reading RAM), its value
/// dates a death to within 100 ms; today it convicted the WFI freeze.
static HEARTBEAT: thyra_kernel::task::Task<2048> = thyra_kernel::task::Task::new();

fn heartbeat() {
    let tick = (board::SHARED_SRAM.base + board::BATT_MAILBOX_OFF + 16) as *mut u32;
    let mut n = 0u32;
    loop {
        n += 1;
        unsafe { core::ptr::write_volatile(tick, n) };
        thyra_kernel::sched::sleep_ms(100);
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
    HEARTBEAT.spawn("heartbeat", 4, heartbeat).unwrap();
    // Register the on-board NOR flash (and console) so `/dev`, `mount`
    // and disk-loaded programs work in every image, as on other boards.
    devices::register();
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(board::CPU_HZ);
}

/// Idle must NOT execute WFI on this SoC: sleep stops the CPU clock
/// and SysTick (the kernel's only tick) freezes with it, so the first
/// quiet idle period is a sleep nothing ever ends. Both cores froze
/// ~150 ms after every standalone boot exactly this way, while an
/// attached debugger (which keeps the core clocked through WFI) made
/// the same firmware look healthy for hours. Spinning costs a few mA;
/// the real cure is a tick source that survives sleep (RTC or TIMER),
/// tracked as follow-up work.
fn idle_spin() {}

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
    // Standalone-death forensics: why did the last reset happen
    // (RESETREAS is sticky; clear after reading), and how many boots
    // has this power cycle seen (a RAM word soft resets do not touch;
    // a climbing count is a boot loop).
    unsafe {
        const RESETREAS: usize = 0x5000_5400;
        let reas = core::ptr::read_volatile(RESETREAS as *const u32);
        core::ptr::write_volatile(RESETREAS as *mut u32, reas);
        let boots = (board::SHARED_SRAM.base + board::BATT_MAILBOX_OFF + 8) as *mut u32;
        let n = core::ptr::read_volatile(boots).wrapping_add(1);
        core::ptr::write_volatile(boots, n);
        thyra_kernel::kprintln!("boot: resetreas {reas:#x}, boot #{n} this power cycle");
    }
    // Bring the shared log ring up (consumer side) and release the
    // network core into it. Supplies first (the LDO cannot feed the
    // radio PA), then the RF front-end, so the very first
    // advertisement the net core sends actually reaches the air.
    dcdc_enable();
    fem_setup();
    unsafe { ByteRing::at(LOG_RING).reset() };
    // The battery mailbox is plain uninitialized RAM until the gauge's
    // first sample; clear it so the net core cannot mistake stale bits
    // for a reading.
    unsafe {
        core::ptr::write_volatile((board::SHARED_SRAM.base + board::BATT_MAILBOX_OFF) as *mut u32, 0)
    };
    release_net_core();
    thyra_kernel::kprintln!("net core released (radio core, cluster 1), FEM in TX mode");
    thyra_kernel::main(&BootInfo {
        arch: "armv8m",
        platform: "thingy53",
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        idle: idle_spin,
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
