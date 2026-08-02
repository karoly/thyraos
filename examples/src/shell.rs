//! Interactive shell on the kernel console.
//!
//! ```text
//! thyra> help              list commands
//! thyra> uptime            tick count and seconds
//! thyra> ps                thread table (id, name, state, priority)
//! thyra> echo hello        prints its arguments
//! thyra> prime 1000000007  ships the job to the worker — on the H745
//!                          that's the Cortex-M4, answering over IPC
//! ```
//!
//! Input arrives through `console::stdin_read()`: interrupt-driven USART
//! RX on the DISCO, a polling pump on QEMU — the shell can't tell.

use thyra_kernel::prelude::*;

// ---- prime worker over IPC (shared with the channel example) --------------

use crate::comm::{channels, is_prime, worker_placement, Job, Reply};

// ---- cross-core ps protocol ------------------------------------------------
// A thread-table entry serialized for the wire: names are copied by value
// (a &'static str pointer is meaningless in the other core's image).

#[repr(C)]
#[derive(Clone, Copy)]
struct PsRequest {
    _pad: u8,
}

const PS_NAME_MAX: usize = 24;

#[repr(C)]
#[derive(Clone, Copy)]
struct PsEntry {
    name: [u8; PS_NAME_MAX],
    name_len: u8,
    id: u8,
    state: u8,
    prio: u8,
    base_prio: u8,
    last: u8,
}

const STATE_NAMES: [&str; 6] = ["ready", "running", "sleeping", "blocked", "exited", "?"];

fn encode_state(s: &str) -> u8 {
    STATE_NAMES.iter().position(|n| *n == s).unwrap_or(5) as u8
}

type PsReqChan = Channel<PsRequest, 2>;
type PsRespChan = Channel<PsEntry, 8>;

static LOCAL_PSQ: PsReqChan = Channel::new();
static LOCAL_PSR: PsRespChan = Channel::new();

fn ps_channels() -> (&'static PsReqChan, &'static PsRespChan) {
    match ipc::shared_region() {
        // SAFETY: platform-reserved region, offsets past the job channels.
        Some(base) => unsafe {
            (
                Channel::at(base + crate::comm::PSQ_OFF),
                Channel::at(base + crate::comm::PSR_OFF),
            )
        },
        None => (&LOCAL_PSQ, &LOCAL_PSR),
    }
}

/// Answers ps queries with this kernel's thread table. Placed wherever the
/// worker lives; on AMP that makes the CM4 enumerable from the CM7 shell.
#[task(name = "sysq", prio = 3, stack = 4096, on = worker_placement())]
fn sysq_main(_: usize) {
    let (psq, psr) = ps_channels();
    loop {
        let _ = psq.recv();
        // Collect first: the threads() callback runs with IRQs masked, so
        // no blocking sends inside it.
        let mut entries = [PsEntry {
            name: [0; PS_NAME_MAX],
            name_len: 0,
            id: 0,
            state: 5,
            prio: 0,
            base_prio: 0,
            last: 0,
        }; 8];
        let mut n = 0;
        sched::threads(|id, name, state, prio, base| {
            let e = &mut entries[n];
            for (i, b) in name.bytes().take(PS_NAME_MAX).enumerate() {
                e.name[i] = b;
                e.name_len = i as u8 + 1;
            }
            e.id = id.index() as u8;
            e.state = encode_state(state);
            e.prio = prio;
            e.base_prio = base;
            n += 1;
        });
        for i in 0..n {
            entries[i].last = (i == n - 1) as u8;
            psr.send(entries[i]);
        }
    }
}

/// App-level "core 1 is up" flag in the shared scratch area (offset
/// +0x1004, past the platform's clock slot; zeroed by the CM7 each boot).
const PEER_READY_MAGIC: u32 = 0xC0FE_0001;

fn peer_ready_slot() -> Option<*mut u32> {
    ipc::shared_region().map(|base| (base + crate::comm::PEER_READY_OFF) as *mut u32)
}

/// Block the prompt until every core has reported in (the worker on the
/// far core raises the flag as its first act), plus a short grace so the
/// log pump flushes the peer's boot lines above the prompt.
fn wait_for_peers() {
    if let Some(slot) = peer_ready_slot() {
        for _ in 0..300 {
            if unsafe { core::ptr::read_volatile(slot) } == PEER_READY_MAGIC {
                sleep(5); // let the peer's boot lines drain through the pump
                return;
            }
            sleep(1);
        }
        kprintln!("(warning: core 1 did not report within 3 s)");
    }
}

#[task(name = "wrk", prio = 3, stack = 8192, on = worker_placement())]
fn wrk_main(_: usize) {
    // Announce this core to the console owner (gates the shell prompt).
    if let Some(slot) = peer_ready_slot() {
        unsafe { core::ptr::write_volatile(slot, PEER_READY_MAGIC) };
    }
    let (jobs, replies) = channels();
    loop {
        let job = jobs.recv();
        let t0 = timer::ticks();
        let is_prime = is_prime(job.n);
        replies.send(Reply {
            id: job.id,
            is_prime,
            cost_ticks: timer::ticks().wrapping_sub(t0),
        });
    }
}

// ---- the shell -------------------------------------------------------------

#[cfg(target_arch = "arm")]
mod hw {
    use super::*;
    use board_current as board;
    use thyra_drivers::stm32h7::{adc, crc, dma, gpio, i2c, tim};
    use thyra_hal::I2cBus;

    pub fn cmd_temp() {
        match adc::Adc::new() {
            None => kprintln!("adc: bring-up failed"),
            Some(mut a) => {
                match (a.temperature_mc(), a.vdda_mv(), a.read(adc::CH_VBAT)) {
                    (Some(t), Some(v), _) => kprintln!(
                        "die temperature {}.{:03} degC, vdda {} mV",
                        t / 1000, (t % 1000).unsigned_abs(), v
                    ),
                    _ => kprintln!("adc: conversion timeout"),
                }
            }
        }
    }

    pub fn cmd_now() {
        static INIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !INIT.swap(true, core::sync::atomic::Ordering::AcqRel) {
            tim::micros_init();
        }
        let a = tim::micros();
        let b = tim::micros();
        kprintln!("micros: {a} (read-to-read overhead {} us)", b.wrapping_sub(a));
    }

    pub fn cmd_i2cscan() {
        // Route the on-board bus pins once and probe every 7-bit address
        // with a zero-length write.
        static ROUTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !ROUTED.swap(true, core::sync::atomic::Ordering::AcqRel) {
            let scl = gpio::Pin::from_ref(board::I2C4_SCL);
            scl.open_drain();
            scl.into_alternate(board::I2C4_SCL.af);
            let sda = gpio::Pin::from_ref(board::I2C4_SDA);
            sda.open_drain();
            sda.into_alternate(board::I2C4_SDA.af);
            thyra_drivers::stm32h7::rcc::enable(thyra_drivers::stm32h7::rcc::APB4ENR, 7); // I2C4EN
        }
        let mut bus = i2c::I2c::new(&board::I2C4, i2c::timing_100khz_at_100mhz());
        let mut found = 0;
        for addr in 0x08..0x78u8 {
            if bus.write(addr, &[]).is_ok() {
                kprint!("  {addr:#04x}");
                match addr {
                    0x1a => kprint!(" (WM8994 audio codec)"),
                    0x38 => kprint!(" (FT5336 touch)"),
                    _ => {}
                }
                kprintln!("");
                found += 1;
            }
        }
        kprintln!("{found} device(s) on I2C4");
        // The definitive proof: the WM8994's chip-ID register reads 0x8994.
        let mut id = [0u8; 2];
        match bus.write_read(0x1a, &[0x00, 0x00], &mut id) {
            Ok(()) => kprintln!("codec id register: {:#06x}", u16::from_be_bytes(id)),
            Err(e) => kprintln!("codec id read failed: {e:?}"),
        }
    }

    pub fn cmd_crc() {
        let mut c = crc::Crc::new();
        let data = [0x12345678u32, 0x9ABCDEF0, 0xDEADBEEF, 0xC0FFEE00];
        let hw = c.checksum(&data);
        // Bitwise soft CRC-32/MPEG-2 as the independent cross-check.
        let mut sw: u32 = 0xFFFF_FFFF;
        for &w in &data {
            sw ^= w;
            for _ in 0..32 {
                sw = if sw & 0x8000_0000 != 0 { (sw << 1) ^ 0x04C1_1DB7 } else { sw << 1 };
            }
        }
        kprintln!(
            "crc32 hw {hw:#010x}, soft {sw:#010x} — {}",
            if hw == sw { "MATCH" } else { "MISMATCH" }
        );
    }

    pub fn cmd_dmatest() {
        // Buffers in AXI SRAM (D1, unused by either image, DMA-reachable —
        // DTCM is not). Cache coherency is handled inside the driver.
        const SRC: usize = 0x2400_0000;
        const DST: usize = 0x2401_0000;
        const WORDS: usize = 16 * 1024; // 64 KiB
        unsafe {
            for i in 0..WORDS {
                core::ptr::write_volatile((SRC as *mut u32).add(i), i as u32 ^ 0xA5A5_5A5A);
                core::ptr::write_volatile((DST as *mut u32).add(i), 0);
            }
            let t0 = super::timer::ticks();
            let ok = dma::Dma::new().copy_words(SRC as *const u32, DST as *mut u32, WORDS);
            let dt = super::timer::ticks().wrapping_sub(t0);
            if !ok {
                kprintln!("dma: transfer timeout");
                return;
            }
            let mut errors = 0;
            for i in 0..WORDS {
                if core::ptr::read_volatile((DST as *const u32).add(i)) != i as u32 ^ 0xA5A5_5A5A {
                    errors += 1;
                }
            }
            kprintln!(
                "dma: 64 KiB mem-to-mem in {dt} tick(s), {errors} error(s) — {}",
                if errors == 0 { "PASS" } else { "FAIL" }
            );
        }
    }
}

fn cmd_help() {
    kprintln!("commands:");
    kprintln!("  help           this text");
    kprintln!("  uptime         ticks since boot");
    kprintln!("  ps             thread table (all cores)");
    kprintln!("  free           stack high-water marks (this core)");
    kprintln!("  kill <id>      terminate a thread (this core)");
    kprintln!("  heartbeat on|off  uptime chatter (this core)");
    kprintln!("  echo <args>    print arguments");
    kprintln!("  prime <n>      ask the worker core whether n is prime");
    kprintln!("  overflow       (test) a victim thread overflows; watch it die cleanly");
    kprintln!("  temp | now | i2cscan | crc | dmatest   peripheral drivers (hardware)");
}

fn cmd_uptime() {
    let t = timer::ticks();
    kprintln!("up {} s ({} ticks at {} Hz)", t / timer::TICK_HZ as u32, t, timer::TICK_HZ);
}

fn ps_row(core: u8, id: u32, name: &str, state: &str, prio: u8, base: u8) {
    if prio == base {
        kprintln!("  c{core} {id:>2} {name:<20} {state:<9} {prio}");
    } else {
        kprintln!("  c{core} {id:>2} {name:<20} {state:<9} {prio} (base {base})");
    }
}

fn cmd_ps() {
    kprintln!("  core id name                 state     prio");
    let here = task::current_core().0;
    sched::threads(|id, name, state, prio, base| {
        ps_row(here, id.index() as u32, name, state, prio, base);
    });

    // On AMP systems, ask the other core for its table too.
    if ipc::shared_region().is_some() {
        let (psq, psr) = ps_channels();
        while psr.try_recv().is_some() {} // drop stale rows from a dead query
        if psq.try_send(PsRequest { _pad: 0 }).is_err() {
            kprintln!("  (cm4: query channel not ready)");
            return;
        }
        loop {
            match psr.recv_timeout(100) {
                None => {
                    kprintln!("  (cm4: no response)");
                    break;
                }
                Some(e) => {
                    let name = core::str::from_utf8(&e.name[..e.name_len as usize]).unwrap_or("?");
                    let state = STATE_NAMES[(e.state as usize).min(5)];
                    ps_row(1, e.id as u32, name, state, e.prio, e.base_prio);
                    if e.last != 0 {
                        break;
                    }
                }
            }
        }
    }
}

fn cmd_prime(arg: Option<&str>) {
    let Some(n) = arg.and_then(|a| a.parse::<u64>().ok()) else {
        kprintln!("usage: prime <n>");
        return;
    };
    let (jobs, replies) = channels();
    let t0 = timer::ticks();
    jobs.send(Job { id: 1, n });
    let reply = replies.recv();
    let rtt = timer::ticks().wrapping_sub(t0);
    kprintln!(
        "{n} is {}prime (worker c{} answered in {} ticks, roundtrip {rtt})",
        if reply.is_prime { "" } else { "NOT " },
        if ipc::shared_region().is_some() { 1 } else { 0 },
        reply.cost_ticks,
    );
}

fn cmd_free() {
    kprintln!("  id name                 stack used/total");
    sched::threads(|id, name, _state, _prio, _base| match sched::stack_usage(id) {
        Some((used, total)) => {
            kprintln!("  {:>2} {name:<20} {used:>5}/{total} bytes", id.index())
        }
        None => kprintln!("  {:>2} {name:<20}     -/- (boot stack)", id.index()),
    });
}

fn cmd_kill(arg: Option<&str>) {
    let Some(id) = arg.and_then(|a| a.parse::<usize>().ok()) else {
        kprintln!("usage: kill <id>");
        return;
    };
    match sched::kill(ThreadId::from_index(id)) {
        Ok(()) => kprintln!("thread {id} killed"),
        Err(e) => kprintln!("kill {id}: {e}"),
    }
}

fn cmd_heartbeat(arg: Option<&str>) {
    match arg {
        Some("on") => timer::set_heartbeat(true),
        Some("off") => timer::set_heartbeat(false),
        _ => kprintln!("usage: heartbeat on|off"),
    }
}

static VICTIM: Task<2048> = Task::new();

fn victim_main() {
    let _ = core::hint::black_box(deep(1_000_000));
}

fn deep(n: u32) -> u32 {
    let pad = core::hint::black_box([n; 24]);
    if n == 0 {
        pad[0]
    } else {
        pad[0].wrapping_add(deep(n - 1))
    }
}

fn execute(line: &str) {
    let mut words = line.split_whitespace();
    match words.next() {
        None => {}
        Some("help") => cmd_help(),
        Some("uptime") => cmd_uptime(),
        Some("ps") => cmd_ps(),
        Some("echo") => {
            let mut first = true;
            for w in words {
                kprint!("{}{w}", if first { "" } else { " " });
                first = false;
            }
            kprintln!("");
        }
        #[cfg(target_arch = "arm")]
        Some("temp") => hw::cmd_temp(),
        #[cfg(target_arch = "arm")]
        Some("now") => hw::cmd_now(),
        #[cfg(target_arch = "arm")]
        Some("i2cscan") => hw::cmd_i2cscan(),
        #[cfg(target_arch = "arm")]
        Some("crc") => hw::cmd_crc(),
        #[cfg(target_arch = "arm")]
        Some("dmatest") => hw::cmd_dmatest(),
        Some("overflow") => {
            kprintln!("spawning a sacrificial thread that recurses into its stack guard...");
            match VICTIM.spawn("victim", 3, victim_main) {
                Ok(id) => {
                    sched::join(id); // the fault handler turns the overflow into a clean exit
                    VICTIM.release();
                    kprintln!("victim terminated and reaped; the kernel never blinked");
                }
                Err(e) => kprintln!("spawn failed: {e:?}"),
            }
        }
        Some("free") => cmd_free(),
        Some("kill") => cmd_kill(words.next()),
        Some("heartbeat") => cmd_heartbeat(words.next()),
        Some("prime") => cmd_prime(words.next()),
        Some(cmd) => kprintln!("unknown command '{cmd}' (try: help)"),
    }
}

#[task(name = "shell", prio = 2, stack = 8192, on = core(0))]
fn shell_main(_: usize) {
    let (jobs, replies) = channels();
    jobs.reset();
    replies.reset();
    let (psq, psr) = ps_channels();
    psq.reset();
    psr.reset();

    wait_for_peers();
    kprintln!("ThyraOS shell — type 'help'");
    let mut line = [0u8; 128];
    let mut len = 0;
    kprint!("thyra> ");
    loop {
        let b = console::stdin_read();
        match b {
            b'\r' | b'\n' => {
                kprintln!("");
                execute(core::str::from_utf8(&line[..len]).unwrap_or(""));
                len = 0;
                kprint!("thyra> ");
            }
            0x08 | 0x7f => {
                if len > 0 {
                    len -= 1;
                    kprint!("\x08 \x08");
                }
            }
            0x20..=0x7e => {
                if len < line.len() {
                    line[len] = b;
                    len += 1;
                    kprint!("{}", b as char);
                }
            }
            _ => {} // ignore control chars / escape sequences
        }
    }
}
