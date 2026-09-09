//! Core 1's lifecycle and the cross-core plumbing, from core 0's side.
//!
//! Core 1 is held in reset until this core writes `CPBOOT` with its
//! vector table and `CPUCTRL` with the clock enabled and the reset
//! released, both writes carrying the 0xC0C4 key in the upper half
//! (the header's `SYSCON_CPUCTRL_PROT`). Before that the shared area
//! is prepared: the log ring reset, the boot gate closed, the main
//! clock published. The peer writes its console into the ring and
//! this core's pump forwards it. The mailbox is the doorbell each way:
//! this core rings core 1 through `MBOXIRQ[1].IRQSET` and takes core
//! 1's rings on `MBOXIRQ[0]`, NVIC line 54 on both cores.

use core::ptr::{read_volatile, write_volatile};

use board_current as board;
use thyra_drivers::mcxn::syscon;
use thyra_kernel::ipc::ByteRing;
use thyra_kernel::{kprintln, sched};

pub(crate) const LOG_RING: usize = board::SHARED_SRAM.base + board::LOG_RING_OFF;
pub(crate) const SHARED_IPC: usize = board::SHARED_SRAM.base + board::APP_IPC_OFF;
const HZ_SLOT: usize = SHARED_IPC + 0x1000;
const CORE_GATE: usize = SHARED_IPC + board::CORE_GATE_OFF;

const SYSCON: usize = 0x4000_0000;
const CPUCTRL: usize = SYSCON + 0x800;
const CPBOOT: usize = SYSCON + 0x804;
const CPUSTAT: usize = SYSCON + 0x80C;
/// The upper-half key every CPUCTRL write needs, plus bit 15, which
/// NXP's multicore manager sets with it on the LPC55 and here alike.
const CPUCTRL_KEY: u32 = (0xC0C4 << 16) | 0x8000;
/// As on the LPC55 (whose manual reads them the other way round):
/// bit 3 set is the clock ON, bit 5 set is the reset HELD. The ROM
/// hands core 0 over with `CPUCTRL` 0x28: core 1 clocked, in reset.
const CPU1CLKEN: u32 = 1 << 3;
const CPU1RSTEN: u32 = 1 << 5;

const MAILBOX: usize = 0x400B_2000;
/// `MBOXIRQ[1].IRQSET`: raise core 1's request.
const IRQ1SET: usize = MAILBOX + 0x014;
/// `MBOXIRQ[0].IRQCLR`: acknowledge this core's request.
const IRQ0CLR: usize = MAILBOX + 0x008;
pub(crate) const MAILBOX_IRQ: usize = 54;

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

fn ring() -> &'static ByteRing {
    unsafe { ByteRing::at(LOG_RING) }
}

/// Ring core 1's doorbell.
pub(crate) fn ring_core1() {
    set(IRQ1SET, 1);
}

/// Core 1 rang: acknowledge and let the IPC layer wake the waiter.
pub(crate) fn doorbell_irq() {
    set(IRQ0CLR, 0xFFFF_FFFF);
    thyra_kernel::ipc::doorbell_isr();
}

/// The shared area from scratch, with the gate closed and the clock
/// published, before core 1 can look at any of it.
pub(crate) fn shared_init(cpu_hz: u32) {
    syscon::enable(syscon::MAILBOX);
    set(CORE_GATE, 0);
    set(HZ_SLOT, cpu_hz);
    ring().reset();
}

/// Whether core 1 is out of reset with its clock on, from `CPUCTRL`.
pub(crate) fn running() -> bool {
    let c = reg(CPUCTRL);
    c & CPU1CLKEN != 0 && c & CPU1RSTEN == 0
}

/// Release core 1 into its image: vector table, clock on with the
/// reset held, then the reset released, then the gate.
pub(crate) fn start() {
    if reg(CPBOOT) != board::CORE1_IMAGE_ADDR as u32
        && reg(board::CORE1_IMAGE_ADDR as usize) == 0xFFFF_FFFF
    {
        return kprintln!("core1: no image at {:#x} (flash it with the board)", board::CORE1_IMAGE_ADDR);
    }
    set(CPBOOT, board::CORE1_IMAGE_ADDR as u32);
    let keep = reg(CPUCTRL) & 0xFFFF & !(CPU1CLKEN | CPU1RSTEN);
    set(CPUCTRL, CPUCTRL_KEY | keep | CPU1CLKEN | CPU1RSTEN);
    set(CPUCTRL, CPUCTRL_KEY | keep | CPU1CLKEN);
    set(CORE_GATE, board::CORE_GATE_RUN);
}

/// Hold core 1 in reset with its clock off, and close the gate so a
/// later start finds it waiting again.
pub(crate) fn stop() {
    set(CORE_GATE, 0);
    let keep = reg(CPUCTRL) & 0xFFFF & !(CPU1CLKEN | CPU1RSTEN);
    set(CPUCTRL, CPUCTRL_KEY | keep | CPU1RSTEN);
}

/// Forward core 1's console lines to ours.
pub(crate) static LOG_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

pub(crate) fn log_pump() {
    let ring = ring();
    let mut line = [0u8; 160];
    let mut n = 0;
    loop {
        while let Some(b) = ring.pop() {
            line[n] = b;
            n += 1;
            if b == b'\n' || n == line.len() {
                thyra_kernel::console::emit_raw(&line[..n]);
                n = 0;
            }
        }
        sched::sleep(2);
    }
}

thyra_cmd::command!("core", "core [start|stop|restart]: peer core lifecycle", |args| {
    match args.trim() {
        "" => {
            let st = reg(CPUSTAT);
            kprintln!(
                "core 1 {} (CPUCTRL {:#010x}, CPBOOT {:#010x}, {}{})",
                if running() { "running" } else { "held in reset" },
                reg(CPUCTRL),
                reg(CPBOOT),
                if st & (1 << 1) != 0 { "sleeping" } else { "awake" },
                if st & (1 << 3) != 0 { ", LOCKED UP" } else { "" }
            );
        }
        "start" => {
            if running() {
                return kprintln!("core 1 is already running");
            }
            shared_init(crate::CPU_HZ.load(core::sync::atomic::Ordering::Relaxed));
            start();
        }
        "stop" => stop(),
        "restart" => {
            stop();
            sched::sleep_ms(10);
            shared_init(crate::CPU_HZ.load(core::sync::atomic::Ordering::Relaxed));
            start();
        }
        _ => kprintln!("usage: core [start|stop|restart]"),
    }
});
