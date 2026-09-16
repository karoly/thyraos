//! The FRDM-MCXN947 board application: the NPU demo's board side.
//!
//! A host tool (`tools/npu-demo`) streams accelerometer windows to
//! this board over Ethernet; the board classifies each on the eIQ
//! Neutron accelerator, shows the machine's state on the RGB LED and
//! answers every window with a verdict, so the host is both the demo's
//! page and its test. The plan, the wire format and the numbers that
//! judge each phase are in `docs/plan-npu-demo.md`.
//!
//! This is phase 1: the network path. `demo-net` brings the link up
//! and sends a beacon once a second; `demo-rx` binds the window port
//! and answers every window with a verdict of class "unknown", echoing
//! its sequence number and reporting gaps, so the host's echo check and
//! its soak can prove that datagrams reach a task and come back. The
//! model and the LED rules come in the phases after.

#![no_std]

use core::sync::atomic::{AtomicU32, Ordering};

use board_current as board;
use thyra_kernel::prelude::*;
use thyra_npu_demo_wire as wire;
use thyra_platform::net;

// The demo leaves you at the shell; the board app registers it as the
// image's default app, like the pico showcase does.
thyra_kernel::default_app!("shell", thyra_shell::spawn_hook);

/// The image's entry: every registered `#[task]`, the platform's and
/// this app's.
pub fn spawn_all(core: CoreId, cluster: ClusterId) {
    thyra_kernel::task::spawn_registered(core, cluster);
}

/// The ring the bound port delivers into: four full-size datagrams.
static mut RX_RING: [u8; 4 * net::UDP_SLOT] = [0; 4 * net::UDP_SLOT];

static SEEN: AtomicU32 = AtomicU32::new(0);
static ANSWERED: AtomicU32 = AtomicU32::new(0);
static GAPS: AtomicU32 = AtomicU32::new(0);
static BAD: AtomicU32 = AtomicU32::new(0);
static LAST_SEQ: AtomicU32 = AtomicU32::new(u32::MAX);
static BEACONS_SENT: AtomicU32 = AtomicU32::new(0);
static BEACONS_FAILED: AtomicU32 = AtomicU32::new(0);
/// The LED state the board is in, as the wire names it.
static LED: AtomicU32 = AtomicU32::new(wire::LED_BLUE as u32);

#[task(name = "demo-net", prio = 3, stack = 4096, on = Placement::core(0))]
fn demo_net(_: usize) {
    // Let the boot banner and the platform's bring-up land first.
    sleep_ms(1500);
    if let Err(e) = net::up(net::Want::Wired) {
        kprintln!("demo: network: {e}; `net eth` by hand, then `demo`");
    }
    // Calibrating, until a model says otherwise.
    if let Some(mut blue) = board::take_led(2) {
        blue.on();
    }
    let mut buf = [0u8; wire::BEACON_LEN];
    loop {
        sleep_ms(1000);
        let Some(ip) = net::ip() else { continue };
        let b = wire::Beacon {
            ip,
            led: LED.load(Ordering::Relaxed) as u8,
            uptime_s: timer::ticks() / timer::TICK_HZ as u32,
            seen: SEEN.load(Ordering::Relaxed),
            dropped: GAPS.load(Ordering::Relaxed),
        };
        if let Some(n) = b.encode(&mut buf) {
            if net::udp_send([255, 255, 255, 255], wire::PORT_BEACON, wire::PORT_BEACON, &buf[..n]) {
                BEACONS_SENT.fetch_add(1, Ordering::Relaxed);
            } else {
                BEACONS_FAILED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

#[task(name = "demo-rx", prio = 2, stack = 6144, on = Placement::core(0))]
fn demo_rx(_: usize) {
    // SAFETY: this task is the ring's only user; the port keeps it forever.
    let ring = unsafe { &mut *core::ptr::addr_of_mut!(RX_RING) };
    let port = match net::udp_bind(wire::PORT_WINDOW, ring) {
        Ok(p) => p,
        Err(e) => return kprintln!("demo: {e}"),
    };
    let mut buf = [0u8; net::UDP_SLOT - 8];
    let mut out = [0u8; wire::VERDICT_LEN];
    loop {
        let Some(d) = port.recv(&mut buf, 500) else { continue };
        let Some((w, _samples)) = wire::Window::decode(&buf[..d.len]) else {
            BAD.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let seen = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
        let last = LAST_SEQ.swap(w.seq, Ordering::Relaxed);
        let mut flags = wire::FLAG_CALIBRATING;
        if last != u32::MAX && w.seq != last.wrapping_add(1) {
            GAPS.fetch_add(1, Ordering::Relaxed);
            flags |= wire::FLAG_GAP;
        }
        let v = wire::Verdict {
            seq: w.seq,
            class: wire::CLASS_UNKNOWN,
            confidence: 0,
            led: LED.load(Ordering::Relaxed) as u8,
            flags,
            npu_us: 0,
            seen,
            dropped: GAPS.load(Ordering::Relaxed) + port.dropped.load(Ordering::Relaxed),
            scores: [0; 4],
        };
        if let Some(n) = v.encode(&mut out) {
            if net::udp_send(d.src_ip, d.src_port, wire::PORT_WINDOW, &out[..n]) {
                ANSWERED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

thyra_cmd::command!("demo", "demo: the NPU demo's state and counters", |_| {
    match net::ip() {
        Some(ip) => kprintln!("  address {}.{}.{}.{}, windows on port {}, beacons to {}", ip[0], ip[1], ip[2], ip[3], wire::PORT_WINDOW, wire::PORT_BEACON),
        None => kprintln!("  no address yet (`net eth`)"),
    }
    kprintln!(
        "  beacons sent {}, failed to send {}",
        BEACONS_SENT.load(Ordering::Relaxed),
        BEACONS_FAILED.load(Ordering::Relaxed)
    );
    kprintln!(
        "  windows seen {}, answered {}, sequence gaps {}, malformed {}, led {}",
        SEEN.load(Ordering::Relaxed),
        ANSWERED.load(Ordering::Relaxed),
        GAPS.load(Ordering::Relaxed),
        BAD.load(Ordering::Relaxed),
        match LED.load(Ordering::Relaxed) as u8 {
            wire::LED_BLUE => "blue (calibrating)",
            wire::LED_GREEN => "green",
            wire::LED_YELLOW => "yellow",
            _ => "red",
        }
    );
});
