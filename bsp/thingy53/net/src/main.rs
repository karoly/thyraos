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
        idle: thyra_arch_armv7em::wait_for_interrupt,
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

/// BLE advertiser. Builds a connectable-undirected advertising PDU
/// once (random static address, Flags, the Battery Service UUID, the
/// device name, and battery level as service data) and re-sends it on
/// all three primary channels at a steady interval. Connections are
/// not answered yet: this makes the Thingy discoverable, the first
/// visible sign of Bluetooth. Battery is a placeholder until the fuel
/// gauge is wired.
static ADVERTISER: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

/// A random static address: the top two bits of the most-significant
/// byte are 1, per the BLE spec. Stable per build, unique enough here.
const ADV_ADDR: [u8; 6] = [0x53, 0x59, 0x52, 0x48, 0x54, 0xC0];
const DEVICE_NAME: &[u8] = b"ThyraOS-53";
const BATTERY_SERVICE: [u8; 2] = [0x0F, 0x18]; // 0x180F, little-endian on air

fn build_adv_pdu(buf: &mut [u8], battery_pct: u8) -> usize {
    // BLE PDU header: ADV_IND (type 0) with TxAdd=1 (random address).
    buf[0] = 0x40;
    // buf[1] is the length, filled in once the payload is laid out.
    buf[2..8].copy_from_slice(&ADV_ADDR);
    let mut n = 8;
    let mut ad = |buf: &mut [u8], n: &mut usize, ty: u8, body: &[u8]| {
        buf[*n] = 1 + body.len() as u8;
        buf[*n + 1] = ty;
        buf[*n + 2..*n + 2 + body.len()].copy_from_slice(body);
        *n += 2 + body.len();
    };
    ad(buf, &mut n, 0x01, &[0x06]); // Flags: LE General Disc, BR/EDR off
    ad(buf, &mut n, 0x03, &BATTERY_SERVICE); // complete 16-bit UUID list
    ad(buf, &mut n, 0x16, &[BATTERY_SERVICE[0], BATTERY_SERVICE[1], battery_pct]); // service data
    ad(buf, &mut n, 0x09, DEVICE_NAME); // complete local name
    buf[1] = (n - 2) as u8; // payload = AdvA + AD structures
    n
}

fn advertiser() {
    use thyra_drivers::nrf53::radio::Radio;
    let radio = Radio::up(&board::RADIO, &board::NET_CLOCK);
    thyra_kernel::kprintln!("net: radio up, advertising as {:?}", core::str::from_utf8(DEVICE_NAME).unwrap());
    let mut pdu = [0u8; 39];
    let battery = 100u8; // placeholder; real fuel gauge is a later step
    let len = build_adv_pdu(&mut pdu, battery);
    let (mut beats, mut tx_done) = (0u32, 0u32);
    loop {
        tx_done += radio.advertise(&pdu[..len]);
        beats += 1;
        if beats % 100 == 0 {
            // tx_done should be 3x beats if every channel keys.
            thyra_kernel::kprintln!("net: {beats} bursts, {tx_done} TX completed (batt {battery}%)");
        }
        thyra_kernel::sched::sleep_ms(100); // ~10 Hz advertising
    }
}

fn platform_tasks() {
    ADVERTISER.spawn("ble-adv", 2, advertiser).unwrap();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC (net): {info}");
    thyra_arch_armv7em::park()
}
