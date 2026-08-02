//! The kernel shell (feature `thyra-kernel/shell`) plus this example's
//! value-added commands: cross-core `psall`, `prime` computed by the
//! worker core, and the STM32H7 driver test bench (`temp`, `now`,
//! `i2cscan`, `crc`, `dmatest`).
//!
//! Everything registers through `thyra_kernel::command!` — the same
//! pattern your application uses to add its own commands.

use thyra_kernel::prelude::*;

use crate::comm::{channels, is_prime, worker_placement, Job, Reply};

// ---- prime worker (may live on the other core) -----------------------------

#[task(name = "wrk", prio = 3, stack = 8192, on = worker_placement())]
fn wrk_main(_: usize) {
    let (jobs, replies) = channels();
    // First act on an AMP peer: raise the ready flag (diagnostics only).
    if let Some(base) = ipc::shared_region() {
        unsafe { core::ptr::write_volatile((base + crate::comm::PEER_READY_OFF) as *mut u32, 1) };
    }
    loop {
        let job = jobs.recv();
        let t0 = timer::ticks();
        let p = is_prime(job.n);
        replies.send(Reply { id: job.id, is_prime: p, cost_ticks: timer::ticks().wrapping_sub(t0) });
    }
}

#[task(name = "chan-init", prio = 1, stack = 2048, on = Placement::Core(CoreId(0)))]
fn chan_init(_: usize) {
    // Owning side brings the channels up once, then exits.
    let (jobs, replies) = channels();
    jobs.reset();
    replies.reset();
    let (psq, psr) = ps_channels();
    psq.reset();
    psr.reset();
    crate::comm::key_channel().reset();
}

/// Remote shell server: a full shell session on the peer core, fed by the
/// keystroke tunnel; its output rides the log ring home. AMP only.
fn remote_shell_placement() -> Placement {
    if ipc::shared_region().is_some() {
        Placement::Cluster(ClusterId(1))
    } else {
        Placement::Core(CoreId(255)) // matches nothing: no peer, no server
    }
}

#[task(name = "rshell", prio = 2, stack = 8192, on = remote_shell_placement())]
fn rshell_main(_: usize) {
    fn read_key() -> u8 {
        crate::comm::key_channel().recv()
    }
    fn try_key() -> Option<u8> {
        crate::comm::key_channel().try_recv()
    }
    thyra_kernel::shell::serve("cm4> ", read_key, try_key);
}

thyra_kernel::command!("connect", "shell into the peer core (ctrl-d detaches)", |_| {
    if ipc::shared_region().is_none() {
        return kprintln!("no peer core on this target");
    }
    let keys = crate::comm::key_channel();
    kprintln!("connected to cm4 — ctrl-d to detach");
    keys.send(b'\r'); // coax the remote prompt out
    loop {
        let b = console::stdin_read();
        if b == 0x04 {
            return kprintln!("(detached)");
        }
        keys.send(b);
    }
});

thyra_kernel::command!("prime", "prime <n>: ask the worker core", |args| {
    let Ok(n) = args.parse::<u64>() else {
        return kprintln!("usage: prime <n>");
    };
    let (jobs, replies) = channels();
    let t0 = timer::ticks();
    jobs.send(Job { id: 1, n });
    match replies.recv_timeout(200) {
        None => kprintln!("worker did not answer"),
        Some(r) => kprintln!(
            "{n} is {}prime (worker computed in {} ticks, roundtrip {})",
            if r.is_prime { "" } else { "NOT " },
            r.cost_ticks,
            timer::ticks().wrapping_sub(t0),
        ),
    }
});

// ---- cross-core ps ---------------------------------------------------------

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

type PsReqChan = Channel<PsRequest, 2>;
type PsRespChan = Channel<PsEntry, 8>;

static LOCAL_PSQ: PsReqChan = Channel::new();
static LOCAL_PSR: PsRespChan = Channel::new();

fn ps_channels() -> (&'static PsReqChan, &'static PsRespChan) {
    match ipc::shared_region() {
        // SAFETY: platform-reserved region; this example is the only user.
        Some(base) => unsafe {
            (
                Channel::at(base + crate::comm::PSQ_OFF),
                Channel::at(base + crate::comm::PSR_OFF),
            )
        },
        None => (&LOCAL_PSQ, &LOCAL_PSR),
    }
}

/// Serves this kernel's thread table to the console core.
#[task(name = "sysq", prio = 3, stack = 4096, on = worker_placement())]
fn sysq_main(_: usize) {
    let (psq, psr) = ps_channels();
    loop {
        let _ = psq.recv();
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
            e.state = STATE_NAMES.iter().position(|s| *s == state).unwrap_or(5) as u8;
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

thyra_kernel::command!("psall", "thread table, all cores", |_| {
    kprintln!("  core id name                 state     prio");
    let here = task::current_core();
    sched::threads(|id, name, state, prio, base| {
        kprintln!("  c{here}  {:>2} {name:<20} {state:<9} {prio} (base {base})", id.index());
    });
    if ipc::shared_region().is_none() || task::current_core().0 != 0 {
        return; // single kernel, or already ON the remote core
    }
    let (psq, psr) = ps_channels();
    while psr.try_recv().is_some() {}
    if psq.try_send(PsRequest { _pad: 0 }).is_err() {
        return kprintln!("  (peer: query channel not ready)");
    }
    loop {
        match psr.recv_timeout(100) {
            None => return kprintln!("  (peer: no response)"),
            Some(e) => {
                let name = core::str::from_utf8(&e.name[..e.name_len as usize]).unwrap_or("?");
                kprintln!(
                    "  c1  {:>2} {name:<20} {:<9} {} (base {})",
                    e.id,
                    STATE_NAMES[(e.state as usize).min(5)],
                    e.prio,
                    e.base_prio
                );
                if e.last != 0 {
                    return;
                }
            }
        }
    }
});

// ---- RTD16xx (XpressReal T3) driver test bench -----------------------------

#[cfg(feature = "rtd16xx-bench")]
mod rtd16xx_hw {
    use super::*;
    use board_current as board;
    use thyra_drivers::rtd16xx::thermal::Thermal;

    thyra_kernel::command!("temp", "die temperature (RTD1619B sensor)", |_| {
        // SAFETY: the board declares both blocks; the shell is the only
        // user and the sensor is stateless once configured.
        let t = unsafe { Thermal::new(board::THERMAL.base, board::SCPU_WRAPPER.base) };
        t.configure();
        // The vendor's rtd1619b descriptor states reset_time_ms = 12.
        thyra_kernel::sched::sleep_ms(thyra_drivers::rtd16xx::thermal::SETTLE_MS);
        let (s0, s1) = t.status();
        let mc = t.read_millicelsius();
        kprintln!(
            "die temperature {}.{:02} degC (status {s0:#010x} {s1:#010x})",
            mc / 1000,
            (mc % 1000).unsigned_abs() / 10
        );
    });
}

// ---- XMC4 driver test bench ------------------------------------------------

#[cfg(feature = "xmc4-bench")]
mod xmc_hw {
    use super::*;
    use thyra_drivers::xmc4::{ccu4, dts, fce};

    thyra_kernel::command!("temp", "die temperature (SCU DTS)", |_| {
        match dts::measure() {
            None => kprintln!("dts: measurement timeout"),
            Some((raw, milli_c)) => kprintln!(
                "die temperature {}.{:02} degC (raw {raw})",
                milli_c / 1000,
                (milli_c % 1000).unsigned_abs() / 10
            ),
        }
    });

    thyra_kernel::command!("now", "microsecond timebase (CCU4)", |_| {
        kprintln!("micros: {}", ccu4::micros()); // started by the platform
    });

    thyra_kernel::command!("crc", "hardware CRC vs soft cross-check (FCE)", |_| {
        let mut c = fce::Crc::new();
        let data = [0x12345678u32, 0x9ABCDEF0, 0xDEADBEEF, 0xC0FFEE00];
        let hw = c.checksum(&data);
        // Verified on silicon: the FCE computes the same CRC-32/MPEG-2 as
        // the STM32 CRC unit (both give 0x24964540 for this data), so one
        // reference implementation serves both boards.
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
    });
}

// ---- STM32H7 driver test bench ---------------------------------------------

#[cfg(feature = "stm32h7-bench")]
mod hw {
    use super::*;
    use board_current as board;
    use thyra_drivers::stm32h7::{adc, crc, dma, gpio, i2c, tim};
    use thyra_hal::I2cBus;

    thyra_kernel::command!("temp", "die temperature + vdda (ADC)", |_| {
        match adc::Adc::new() {
            None => kprintln!("adc: bring-up failed"),
            Some(mut a) => match (a.temperature_mc(), a.vdda_mv()) {
                (Some(t), Some(v)) => kprintln!(
                    "die temperature {}.{:03} degC, vdda {v} mV",
                    t / 1000,
                    (t % 1000).unsigned_abs()
                ),
                _ => kprintln!("adc: conversion timeout"),
            },
        }
    });

    thyra_kernel::command!("now", "microsecond timebase (TIM2)", |_| {
        static INIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !INIT.swap(true, core::sync::atomic::Ordering::AcqRel) {
            tim::micros_init();
        }
        kprintln!("micros: {}", tim::micros());
    });

    thyra_kernel::command!("i2cscan", "scan the on-board I2C4 bus", |_| {
        static ROUTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !ROUTED.swap(true, core::sync::atomic::Ordering::AcqRel) {
            let scl = gpio::Pin::from_ref(board::I2C4_SCL);
            scl.open_drain();
            scl.into_alternate(board::I2C4_SCL.af);
            let sda = gpio::Pin::from_ref(board::I2C4_SDA);
            sda.open_drain();
            sda.into_alternate(board::I2C4_SDA.af);
            thyra_drivers::stm32h7::rcc::enable(thyra_drivers::stm32h7::rcc::APB4ENR, 7);
        }
        let mut bus = i2c::I2c::new(&board::I2C4, i2c::timing_100khz_at_100mhz());
        let mut found = 0;
        for addr in 0x08..0x78u8 {
            if bus.write(addr, &[]).is_ok() {
                kprintln!(
                    "  {addr:#04x}{}",
                    match addr {
                        0x1a => " (WM8994 audio codec)",
                        0x38 => " (FT5336 touch)",
                        _ => "",
                    }
                );
                found += 1;
            }
        }
        kprintln!("{found} device(s) on I2C4");
        let mut id = [0u8; 2];
        match bus.write_read(0x1a, &[0x00, 0x00], &mut id) {
            Ok(()) => kprintln!("codec id register: {:#06x}", u16::from_be_bytes(id)),
            Err(e) => kprintln!("codec id read failed: {e:?}"),
        }
    });

    thyra_kernel::command!("crc", "hardware CRC vs soft cross-check", |_| {
        let mut c = crc::Crc::new();
        let data = [0x12345678u32, 0x9ABCDEF0, 0xDEADBEEF, 0xC0FFEE00];
        let hw = c.checksum(&data);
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
    });

    thyra_kernel::command!("dmatest", "64 KiB DMA mem-to-mem, verified", |_| {
        const SRC: usize = 0x2400_0000;
        const DST: usize = 0x2401_0000;
        const WORDS: usize = 16 * 1024;
        unsafe {
            for i in 0..WORDS {
                core::ptr::write_volatile((SRC as *mut u32).add(i), i as u32 ^ 0xA5A5_5A5A);
                core::ptr::write_volatile((DST as *mut u32).add(i), 0);
            }
            let t0 = timer::ticks();
            let ok = dma::Dma::new().copy_words(SRC as *const u32, DST as *mut u32, WORDS);
            let dt = timer::ticks().wrapping_sub(t0);
            if !ok {
                return kprintln!("dma: transfer timeout");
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
    });
}
