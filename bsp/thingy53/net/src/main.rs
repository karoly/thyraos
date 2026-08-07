//! ThyraOS on the Thingy:53 network core (nRF5340 net core, Cortex-M33,
//! cluster 1). It owns the 2.4 GHz radio; the application core releases
//! it from reset at boot.
//!
//! No console of its own: like the DISCO's M4, it writes its log into a
//! ByteRing in shared RAM (the top of the application core's RAM, which
//! it reaches as a secure external-domain master) and the app core's
//! log-pump forwards it to RTT. Runs at the reset-default 64 MHz.

#![no_std]
#![no_main]

use board_current as board;
use thyra_kernel::ipc::ByteRing;
use thyra_kernel::BootInfo;

const LOG_RING: usize = board::SHARED_RING.base + board::LOG_RING_OFF;

fn ring() -> &'static ByteRing {
    unsafe { ByteRing::at(LOG_RING) }
}

fn putc(b: u8) {
    ring().push(b);
}

fn irq_init() {
    thyra_arch_armv7em::init_irqs_and_timer(board::CPU_HZ);
}

fn measure_cpu_hz() -> u32 {
    0
}

fn no_notify() {}

fn idle_spin() {}

/// The net core carries no loadable application yet; its work lives in
/// `platform_tasks` (the radio). App tasks are a no-op.
fn spawn_all(_: thyra_kernel::task::CoreId, _: thyra_kernel::task::ClusterId) {}

#[no_mangle]
extern "C" fn kmain() -> ! {
    thyra_arch_armv7em::init_cpu(board::NET_IMAGE_ADDR);
    // Wait for the app core to bring the shared ring up before writing.
    while !ring().ready() {}
    thyra_kernel::console::register(putc);
    thyra_kernel::kprintln!("net: M33_NET online (cluster 1, radio core)");
    thyra_kernel::main(&BootInfo {
        arch: "armv8m",
        platform: "thingy53/net",
        dtb: board::DTB.as_ptr() as usize,
        irq_init,
        sync_code: thyra_arch_armv7em::sync_code,
        // No WFI in idle on this SoC: sleep stops the CPU clock and
        // SysTick with it, and the core never wakes (see the app
        // core's idle_spin comment for the full story).
        idle: idle_spin,
        park: thyra_arch_armv7em::park,
        reboot: thyra_arch_armv7em::reboot,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 1,
        cluster_id: 1,
        shared_ipc: 0,
        irq_register: thyra_arch_armv7em::irq_register,
        ipc_notify: no_notify,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_armv7em::SCHED_API,
    })
}

/// The Bluetooth peripheral. Advertises as connectable on the three
/// primary channels, answers scanners, and when an initiator sends
/// CONNECT_IND follows it into a connection: channel hopping, the
/// 150 us turnarounds (hardware-timed in the radio), and an ATT/GATT
/// server carrying the Battery Service. On disconnect it goes right
/// back to advertising. Battery level comes from the application
/// core's gauge through a mailbox word in the shared region.
static BLE: thyra_kernel::task::Task<8192> = thyra_kernel::task::Task::new();

/// A random static address: the top two bits of the most-significant
/// byte are 1, per the BLE spec. Stable per build, unique enough here.
const ADV_ADDR: [u8; 6] = [0x53, 0x59, 0x52, 0x48, 0x54, 0xC0];
const DEVICE_NAME: &[u8] = b"ThyraOS-53";

const BATT_MAILBOX: usize = board::SHARED_RING.base + board::BATT_MAILBOX_OFF;

/// The app core publishes 0xB1 | percent | millivolts as one aligned
/// word; a single read is coherent. None until the first sample lands.
fn battery_pct() -> Option<u8> {
    let w = unsafe { core::ptr::read_volatile(BATT_MAILBOX as *const u32) };
    if w >> 24 == 0xB1 {
        Some((w >> 16) as u8)
    } else {
        None
    }
}

fn ble_task() {
    use thyra_drivers::nrf53::ble_ll::{AdvOutcome, BleLl, ConnEnd, EventOutcome, Link, MicroTimer};
    use thyra_drivers::nrf53::radio::Radio;
    use thyra_net::ble::{self, Host, TxQueue};

    let radio = Radio::up(
        &board::RADIO,
        &board::NET_CLOCK,
        Some(board::FEM_TX_EN),
        Some(board::FEM_RX_EN),
    );
    let timer = MicroTimer::up(&board::NET_TIMER0);
    let mut ll = BleLl::new(radio, timer, ADV_ADDR);
    let mut host = Host::new(DEVICE_NAME);
    let mut txq = TxQueue::new();
    thyra_kernel::kprintln!(
        "net: radio up, {} advertising (connectable)",
        core::str::from_utf8(DEVICE_NAME).unwrap()
    );

    let mut adv = [0u8; 40];
    let mut rsp = [0u8; 40];
    let rsp_len = ble::build_scan_rsp(&mut rsp, &ADV_ADDR, DEVICE_NAME);
    let mut beats = 0u32;
    loop {
        // ---- advertising, ~10 Hz, battery refreshed each burst ----
        let batt = battery_pct().unwrap_or(100);
        let adv_len = ble::build_adv_ind(&mut adv, &ADV_ADDR, DEVICE_NAME, batt);
        let (params, t_end) = loop {
            match ll.advertise_cycle(&adv[..adv_len], &rsp[..rsp_len]) {
                AdvOutcome::Connect(p, t) => break (p, t),
                AdvOutcome::Idle => {}
            }
            beats += 1;
            // Progress counter in app RAM (this core can write it, a
            // lockup reset cannot clear it): the post-mortem value
            // dates this core's death to one beat.
            unsafe {
                core::ptr::write_volatile((BATT_MAILBOX + 12) as *mut u32, beats);
            }
            if beats % 300 == 0 {
                thyra_kernel::kprintln!("net: advertising, {beats} bursts (batt {batt}%)");
            }
            thyra_kernel::sched::sleep_ms(100);
        };

        // ---- connected ----
        thyra_kernel::kprintln!(
            "net: connected, interval {} ms, timeout {} ms, hop {}",
            params.interval as u32 * 125 / 100,
            params.timeout as u32 * 10,
            params.hop
        );
        ll.radio.set_access(params.aa, params.crc_init);
        let mut link = Link::new(&params, t_end);
        host.reset();
        txq.clear();
        host.set_battery(battery_pct().unwrap_or(100), &mut txq);

        let end = loop {
            match ll.conn_event(&mut link, &mut host, &mut txq) {
                EventOutcome::End(e) => break e,
                EventOutcome::Alive => {}
            }
            // Fresh battery readings flow into the GATT value (and a
            // notification, if subscribed) between events.
            if let Some(p) = battery_pct() {
                host.set_battery(p, &mut txq);
            }
            // Sleep off the bulk of the gap to the next event; the
            // engine spins the last stretch precisely. The kernel
            // tick is 10 ms, and sleep_ms can run a rounded-up tick
            // past the request, so leave a whole tick of margin:
            // waking early costs a short interrupts-on spin, waking
            // late costs the anchor.
            let lead = ll.timer.now();
            let gap = link.open_at().wrapping_sub(lead) as i32;
            if gap > 20_000 {
                thyra_kernel::sched::sleep_ms(gap as u32 / 1000 - 12);
            }
        };
        thyra_kernel::kprintln!(
            "net: disconnected ({}), advertising again",
            match end {
                ConnEnd::Terminated => "peer closed",
                ConnEnd::Lost => "supervision timeout",
                ConnEnd::Desynced => "instant passed",
            }
        );
    }
}

fn platform_tasks() {
    BLE.spawn("ble", 2, ble_task).unwrap();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC (net): {info}");
    thyra_arch_armv7em::park()
}
