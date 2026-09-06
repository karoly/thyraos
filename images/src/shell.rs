//! This example's value-added shell commands: the cross-core `ps`
//! view and peer control, `prime` computed by the worker core, the
//! `ptest` kernel self-test, and the per-board driver benches (`temp`,
//! `now`, `i2cscan`, `crc`, `dmatest`, ...) plus the device
//! registration they rely on.
//!
//! The file/device namespace and the Unix file commands it once held
//! now live in `thyra-platform`, so any image (not just this example)
//! gets a usable userland. Everything here registers through
//! `thyra_cmd::command!`, the same pattern your application uses.

use thyra_kernel::prelude::*;

// Pull thyra-platform (the file/device userland and the AMP plane)
// into any shell-example image: its commands and tasks self-register
// via linker sections, which the linker keeps only if the crate is
// referenced.
#[used]
static _PLATFORM_ANCHOR: fn() = thyra_platform::anchor;



// ---- the ABI-table proof app ------------------------------------------------
//
// This function is "an application": it calls NOTHING from
// thyra_kernel. Every service goes through the ABI table it receives,
// via thyra-api's safe wrappers, across a real extern "C" boundary:
// exactly how a disk-loaded app will run once the loader exists. Only
// the `app` command below (the stand-in loader) touches the kernel.

extern "C" fn app_main(raw: *const thyra_api::ThyraApi) {
    // SAFETY: the pointer is the kernel's live table.
    let Ok(api) = (unsafe { thyra_api::Api::from_raw(raw) }) else {
        return;
    };
    api.print("app: hello from behind the ABI table\n");

    let t0 = api.ticks();
    api.sleep_ms(30);
    let slept = api.ticks().wrapping_sub(t0);
    let mut ok = (3..=6).contains(&slept);

    match (api.sem_create(1), api.evt_create(0)) {
        (Ok(sem), Ok(evt)) => {
            ok &= sem.acquire().is_ok();
            ok &= sem.release().is_ok();
            ok &= evt.set(0b110).is_ok();
            ok &= evt.wait(0b010, false, true, 10) == Ok(0b010);
            ok &= matches!(
                evt.wait(0b1000, false, false, 3),
                Err(thyra_api::AbiError::Timeout)
            );
            ok &= sem.destroy().is_ok();
            ok &= evt.destroy().is_ok();
        }
        _ => ok = false,
    }
    api.print(if ok {
        "app: sleep timing, semaphore, events, handle recycling: PASS\n"
    } else {
        "app: FAIL\n"
    });

    // v5 services, still entirely through the table: enumerate the
    // devices the registry holds, the same list `ls /dev` shows.
    api.print("app: devices via the ABI:\n");
    let mut i = 0;
    while let Some(d) = api.device_info(i) {
        let mark = if d.is_flash() {
            " [flash]"
        } else if d.is_block() {
            " [block]"
        } else {
            ""
        };
        api.print("  ");
        api.print(d.name());
        api.print(" (");
        api.print(d.class());
        api.print(")");
        api.print(mark);
        api.print("\n");
        i += 1;
    }

    // v6 filesystem, still entirely through the table. Target the first
    // flash device (else the first block device); it must be mounted
    // (`mount <dev>` first). A round trip: write, read back, list, remove.
    let mut path = [0u8; 64];
    let mut plen = 0usize;
    let mut dev = None;
    let mut j = 0;
    while let Some(d) = api.device_info(j) {
        if d.is_flash() && dev.is_none() {
            dev = Some(d);
        }
        j += 1;
    }
    if dev.is_none() {
        let mut k = 0;
        while let Some(d) = api.device_info(k) {
            if d.is_block() {
                dev = Some(d);
                break;
            }
            k += 1;
        }
    }
    if let Some(d) = dev {
        for part in ["/mnt/", d.name(), "/abitest.txt"] {
            let b = part.as_bytes();
            path[plen..plen + b.len()].copy_from_slice(b);
            plen += b.len();
        }
        let p = core::str::from_utf8(&path[..plen]).unwrap_or("");
        match api.open(p, thyra_api::O_WRITE | thyra_api::O_CREATE | thyra_api::O_TRUNC) {
            Ok(f) => {
                let body = b"written through the filesystem ABI\n";
                let mut fsok = f.write(body) == Ok(body.len());
                fsok &= f.close().is_ok();
                // Read it back.
                let mut buf = [0u8; 64];
                let n = match api.open(p, thyra_api::O_READ) {
                    Ok(r) => {
                        let got = r.read(&mut buf).unwrap_or(0);
                        let _ = r.close();
                        got
                    }
                    Err(_) => 0,
                };
                fsok &= &buf[..n] == &body[..];
                // Stat and remove.
                fsok &= api.stat(p).map(|st| st.size == body.len() as u32).unwrap_or(false);
                fsok &= api.remove(p).is_ok();
                api.print(if fsok {
                    "app: filesystem write/read/stat/remove via the ABI: PASS\n"
                } else {
                    "app: filesystem ABI: FAIL\n"
                });
            }
            Err(thyra_api::AbiError::NoFilesystem) | Err(thyra_api::AbiError::NotFound) => {
                api.print("app: no volume mounted; `mount <dev>` then `app` for the fs test\n");
            }
            Err(_) => api.print("app: filesystem ABI: open failed\n"),
        }
    }
    // reboot is present but obviously not called here.
}

thyra_cmd::command!("app", "run the built-in ABI-table proof app", |_| {
    // The stand-in loader: hand the entry point the table, nothing else.
    let entry: thyra_api::AppEntry = app_main;
    entry(thyra_kernel::api::table());
});

// ---- kernel-primitive self-tests -------------------------------------------
//
// Each new primitive proves itself here, portably (QEMU and silicon
// alike). Software-timer callbacks act as "the other context": they
// run in the timer service task, so cross-context signalling is real.

static PT_FLAGS: EventFlags = EventFlags::new(0);
static PT_RING: ByteRing<64> = ByteRing::new();
static PT_QUEUE: Queue<u32, 4> = Queue::new();
static PT_POOL: Pool<32, 4> = Pool::new();

mod ptest_cbs {
    use super::*;
    use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    pub static FIRED_AT: AtomicU32 = AtomicU32::new(0);
    pub static CANCELLED_FIRED: AtomicU32 = AtomicU32::new(0);
    pub static NOTIFY_TARGET: AtomicUsize = AtomicUsize::new(usize::MAX);

    pub fn record_fire() {
        FIRED_AT.store(timer::ticks() | 1, Ordering::Release);
    }

    pub fn record_cancelled() {
        CANCELLED_FIRED.store(1, Ordering::Release);
    }

    pub fn set_flags() {
        PT_FLAGS.set(0b101);
    }

    pub fn feed_ring() {
        let _ = PT_RING.write(b"ping");
    }

    pub fn feed_queue_a() {
        let _ = PT_QUEUE.try_send(0xA);
    }

    pub fn feed_queue_b() {
        let _ = PT_QUEUE.try_send(0xB);
    }

    pub fn do_notify() {
        let t = NOTIFY_TARGET.load(Ordering::Acquire);
        if t != usize::MAX {
            sched::notify(sched::ThreadId::from_index(t), 0x5);
        }
    }
}

thyra_cmd::command!("ptest", "self-test the kernel primitives (timers, events, ring, queue, pool, notify)", |_| {
    use core::sync::atomic::Ordering;
    use ptest_cbs::*;

    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut check = |name: &str, ok: bool| {
        kprintln!("  {name:<26} {}", if ok { "PASS" } else { "FAIL" });
        if ok { pass += 1 } else { fail += 1 }
    };

    // Software timers: a one-shot fires close to its deadline...
    FIRED_AT.store(0, Ordering::Release);
    let t0 = timer::ticks();
    let armed = swtimer::after(10, record_fire).is_some();
    sched::sleep(20);
    let fired = FIRED_AT.load(Ordering::Acquire);
    let delta = (fired & !1).wrapping_sub(t0);
    check("swtimer one-shot", armed && fired != 0 && (8..=14).contains(&delta));
    // ...and a cancelled one never does.
    CANCELLED_FIRED.store(0, Ordering::Release);
    let id = swtimer::after(10, record_cancelled);
    let cancelled = id.map(swtimer::cancel).unwrap_or(false);
    sched::sleep(20);
    check("swtimer cancel", cancelled && CANCELLED_FIRED.load(Ordering::Acquire) == 0);
    // Periodic: at least 3 fires in ~35 ticks of a 10-tick period.
    FIRED_AT.store(0, Ordering::Release);
    static PERIOD_COUNT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
    fn count_fire() {
        PERIOD_COUNT.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
    }
    PERIOD_COUNT.store(0, Ordering::Release);
    let id = swtimer::every(10, count_fire);
    sched::sleep(36);
    let fired = PERIOD_COUNT.load(Ordering::Acquire);
    if let Some(id) = id {
        swtimer::cancel(id);
    }
    check("swtimer periodic", id.is_some() && (3..=4).contains(&fired));

    // Event flags: the timer sets bits while we block on them.
    PT_FLAGS.clear(0xFFFF_FFFF);
    let t0 = timer::ticks();
    swtimer::after(5, set_flags);
    let got = PT_FLAGS.wait_timeout(0b100, false, true, 50);
    let waited = timer::ticks().wrapping_sub(t0);
    check("eventflags wake", got == Some(0b100) && waited >= 4);
    check("eventflags clear", PT_FLAGS.get() == 0b001); // bit 0 stayed
    check("eventflags all-mode", PT_FLAGS.wait_timeout(0b011, true, false, 5).is_none());

    // Byte ring: blocking read woken by the timer's write...
    let mut buf = [0u8; 16];
    swtimer::after(5, feed_ring);
    let n = PT_RING.read_timeout(&mut buf, 50);
    check("ring wake+data", n == 4 && &buf[..4] == b"ping");
    // ...and overflow drops instead of corrupting.
    let big = [0x55u8; 100];
    let wrote = PT_RING.write(&big);
    let mut drain = [0u8; 100];
    let drained = PT_RING.read(&mut drain);
    check("ring capacity", wrote == 64 && drained == 64 && drain[..64].iter().all(|&b| b == 0x55));

    // Queue: FIFO order, capacity, two producers from timer context.
    while PT_QUEUE.try_recv().is_some() {}
    for v in [1u32, 2, 3, 4] {
        let _ = PT_QUEUE.try_send(v);
    }
    let overflow = PT_QUEUE.try_send(5).is_err();
    let fifo = PT_QUEUE.try_recv() == Some(1) && PT_QUEUE.try_recv() == Some(2);
    check("queue fifo+capacity", overflow && fifo);
    while PT_QUEUE.try_recv().is_some() {}
    swtimer::after(3, feed_queue_a);
    swtimer::after(6, feed_queue_b);
    let a = PT_QUEUE.recv_timeout(50);
    let b = PT_QUEUE.recv_timeout(50);
    check("queue two producers", a == Some(0xA) && b == Some(0xB));
    check("queue timeout", PT_QUEUE.recv_timeout(3).is_none());

    // Pool: exhaustion, isolation, reuse via drop.
    {
        let mut blocks = [PT_POOL.try_alloc(), PT_POOL.try_alloc(), PT_POOL.try_alloc(), PT_POOL.try_alloc()];
        let all = blocks.iter().all(|b| b.is_some());
        let exhausted = PT_POOL.try_alloc().is_none();
        for (i, b) in blocks.iter_mut().enumerate() {
            if let Some(b) = b {
                b[0] = i as u8 ^ 0xA5;
            }
        }
        let intact = blocks
            .iter()
            .enumerate()
            .all(|(i, b)| b.as_ref().map(|b| b[0] == i as u8 ^ 0xA5).unwrap_or(false));
        check("pool exhaust+isolate", all && exhausted && intact);
        blocks[2] = None; // drop one block
        let reused = PT_POOL.try_alloc(); // hold it, or Drop frees it again
        check("pool reuse after free", reused.is_some() && PT_POOL.free_count() == 0);
    }
    check("pool all freed", PT_POOL.free_count() == 4);

    // Task notifications: the timer pokes this very thread.
    NOTIFY_TARGET.store(sched::current().index(), Ordering::Release);
    let _ = sched::try_take_notify();
    swtimer::after(5, do_notify);
    let bits = sched::wait_notify_timeout(50);
    check("notify wake+clear", bits == Some(0x5) && sched::try_take_notify() == 0);
    check("notify timeout", sched::wait_notify_timeout(3).is_none());

    kprintln!("ptest: {pass} passed, {fail} failed");
});

// ---- RTD1619B (XpressReal T3) driver test bench ----------------------------

#[cfg(feature = "rtd16xx-bench")]
mod rtd16xx_hw {
    use super::*;
    use board_current as board;
    use thyra_drivers::rtd16xx::thermal::Thermal;

    thyra_cmd::command!("temp", "die temperature (RTD1619B sensor)", |_| {
        // SAFETY: the board declares both blocks and the shell is the
        // only user.
        let t = unsafe { Thermal::new(board::THERMAL.base, board::SCPU_WRAPPER.base) };
        t.configure();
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

    thyra_cmd::command!("temp", "die temperature (SCU DTS)", |_| {
        match dts::measure() {
            None => kprintln!("dts: measurement timeout"),
            Some((raw, milli_c)) => kprintln!(
                "die temperature {}.{:02} degC (raw {raw})",
                milli_c / 1000,
                (milli_c % 1000).unsigned_abs() / 10
            ),
        }
    });

    thyra_cmd::command!("now", "microsecond timebase (CCU4)", |_| {
        kprintln!("micros: {}", ccu4::micros()); // started by the platform
    });

    thyra_cmd::command!("crc", "hardware CRC vs soft cross-check (FCE)", |_| {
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
            "crc32 hw {hw:#010x}, soft {sw:#010x}: {}",
            if hw == sw { "MATCH" } else { "MISMATCH" }
        );
    });

}

// ---- STM32H7 driver test bench ---------------------------------------------

#[cfg(feature = "nrf53-bench")]
mod nrf_hw {
    use core::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use board_current as board;
    use thyra_drivers::nrf53::pwm;

    static CYCLING: AtomicBool = AtomicBool::new(true);

    /// Hue wheel position (0..768) to RGB in per mille: three linear
    /// crossfades, red to green to blue and back.
    fn wheel(pos: u32) -> (u16, u16, u16) {
        let seg = (pos / 256) % 3;
        let up = ((pos % 256) * pwm::TOP as u32 / 255) as u16;
        let down = pwm::TOP - up;
        match seg {
            0 => (down, up, 0),
            1 => (0, down, up),
            _ => (up, 0, down),
        }
    }

    /// The whole hue wheel every five seconds on the RGB LED. While
    /// this owns the pads (PWM PSEL), the `led` command has no visible
    /// effect; `colorcycle off` parks the LED dark.
    #[task(name = "colorcycle", prio = 3, stack = 2048, on = core(0))]
    fn colorcycle_main(_: usize) {
        let mut led = pwm::Rgb::new(
            board::LED_NODES[0].pin,
            board::LED_NODES[1].pin,
            board::LED_NODES[2].pin,
        );
        const PERIOD_MS: u32 = 5000;
        const STEP_MS: u32 = 20;
        let mut t = 0u32;
        loop {
            if CYCLING.load(Ordering::Relaxed) {
                let (r, g, b) = wheel(t * 768 / PERIOD_MS);
                led.set(r, g, b);
                t = (t + STEP_MS) % PERIOD_MS;
            } else {
                led.set(0, 0, 0);
                t = 0;
            }
            sched::sleep_ms(STEP_MS);
        }
    }

    thyra_cmd::command!("colorcycle", "colorcycle on|off: 5 s hue wheel on the RGB LED", |args| {
        match args.trim() {
            "on" | "" => {
                CYCLING.store(true, Ordering::Relaxed);
                kprintln!("colorcycle: on (full wheel every 5 s)");
            }
            "off" => {
                CYCLING.store(false, Ordering::Relaxed);
                kprintln!("colorcycle: off");
            }
            _ => kprintln!("usage: colorcycle [on|off]"),
        }
    });
}

#[cfg(feature = "stm32h7-bench")]
mod hw {
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;
    use board_current as board;
    use thyra_drivers::stm32h7::{
        adc, crc, dac, dma, dma2d, eth, fmc, gpio, hsem, i2c, iwdg, ltdc, quadspi, rcc, rtc, tim,
    };
    use thyra_hal::I2cBus;

    thyra_cmd::command!("temp", "die temperature + vdda (ADC)", |_| {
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

    thyra_cmd::command!("now", "microsecond timebase (TIM2)", |_| {
        static INIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !INIT.swap(true, core::sync::atomic::Ordering::AcqRel) {
            tim::micros_init();
        }
        kprintln!("micros: {}", tim::micros());
    });

    /// Route I2C4's pins and clock once; every user shares the bus.
    fn i2c4_up() -> i2c::I2c {
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            let scl = gpio::Pin::from_ref(board::I2C4_SCL);
            scl.open_drain();
            scl.into_alternate(board::I2C4_SCL.af);
            let sda = gpio::Pin::from_ref(board::I2C4_SDA);
            sda.open_drain();
            sda.into_alternate(board::I2C4_SDA.af);
            thyra_drivers::stm32h7::rcc::enable(thyra_drivers::stm32h7::rcc::APB4ENR, 7);
        }
        i2c::I2c::new(&board::I2C4, i2c::timing_100khz_at_100mhz())
    }

    thyra_cmd::command!("i2cscan", "scan the on-board I2C4 bus", |_| {
        let mut bus = i2c4_up();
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

    thyra_cmd::command!("crc", "hardware CRC vs soft cross-check", |_| {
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
            "crc32 hw {hw:#010x}, soft {sw:#010x}: {}",
            if hw == sw { "MATCH" } else { "MISMATCH" }
        );
    });

    thyra_cmd::command!("dmatest", "64 KiB DMA mem-to-mem, verified", |_| {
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
                "dma: 64 KiB mem-to-mem in {dt} tick(s), {errors} error(s): {}",
                if errors == 0 { "PASS" } else { "FAIL" }
            );
        }
    });

    thyra_cmd::command!("pwm", "pwm <0..100>: TIM1_CH1 on PA8 (Arduino D5), self-measured", |args| {
        let Ok(duty) = args.trim().parse::<u32>() else {
            return kprintln!("usage: pwm <duty 0..100>");
        };
        let duty = duty.min(100);
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            gpio::Pin::from_ref(board::ARDUINO_D5_TIM1_CH1)
                .into_alternate(board::ARDUINO_D5_TIM1_CH1.af);
        }
        let mut pwm = tim::Pwm::tim1(1, 1_000);
        pwm.set_duty_permille(duty * 10);
        // The proof needs no scope: IDR reflects the pad in AF mode, so
        // sampling it across many periods measures the actual duty.
        let probe = gpio::Pin::from_ref(board::ARDUINO_D5_TIM1_CH1);
        const N: u32 = 200_000;
        let mut high = 0u32;
        for _ in 0..N {
            if probe.level() {
                high += 1;
            }
        }
        let measured = (high * 100 + N / 2) / N;
        kprintln!(
            "pwm: set {duty} %, pad measures {measured} % ({N} samples): {}",
            if measured.abs_diff(duty) <= 3 { "PASS" } else { "FAIL" }
        );
    });

    thyra_cmd::command!("dac", "dac [code]: DAC1_OUT1 (PA4) read back via ADC1", |args| {
        let code: u16 = match args.trim() {
            "" => 2048,
            s => match s.parse() {
                Ok(c) if c < 4096 => c,
                _ => return kprintln!("usage: dac [0..4095]"),
            },
        };
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            gpio::Pin::from_ref(board::DAC1_OUT1).into_analog();
        }
        let mut d = dac::Dac::new();
        d.enable(1);
        d.set(1, code);
        sched::sleep_ms(1);
        let Some(mut a) = adc::Adc::adc1() else {
            return kprintln!("adc1: bring-up failed");
        };
        match a.read(board::DAC1_OUT1_ADC1_CH) {
            None => kprintln!("adc1: conversion timeout"),
            Some(raw) => {
                let read12 = (raw >> 4) as i32;
                let mv = read12 * 3300 / 4095;
                // The output buffer can't reach the rails; mid-codes
                // should land within ~3 % of full scale.
                let pass = (read12 - code as i32).unsigned_abs() <= 123;
                kprintln!(
                    "dac: wrote {code}, pad reads {read12} (~{mv} mV): {}",
                    if pass { "PASS" } else { "FAIL" }
                );
            }
        }
    });

    thyra_cmd::command!("date", "date [hh:mm:ss | yyyy-mm-dd]: RTC calendar", |args| {
        let Some((src, kept)) = rtc::init() else {
            return kprintln!("rtc: no oscillator came up");
        };
        let args = args.trim();
        if !args.is_empty() {
            let mut t = args.split(':');
            let mut d = args.split('-');
            let set_ok = if let (Some(h), Some(m), Some(s)) = (t.next(), t.next(), t.next()) {
                match (h.parse(), m.parse(), s.parse()) {
                    (Ok(h @ 0..24), Ok(m @ 0..60), Ok(s @ 0..60)) => rtc::set_hms(h, m, s),
                    _ => return kprintln!("usage: date [hh:mm:ss | yyyy-mm-dd]"),
                }
            } else if let (Some(y), Some(mo), Some(dy)) = (d.next(), d.next(), d.next()) {
                match (y.parse(), mo.parse(), dy.parse()) {
                    (Ok(y @ 2000..2100), Ok(mo @ 1..=12), Ok(dy @ 1..=31)) => rtc::set_ymd(y, mo, dy),
                    _ => return kprintln!("usage: date [hh:mm:ss | yyyy-mm-dd]"),
                }
            } else {
                return kprintln!("usage: date [hh:mm:ss | yyyy-mm-dd]");
            };
            if !set_ok {
                return kprintln!("rtc: set failed (INIT timeout)");
            }
        }
        let (h, m, s, y, mo, d) = rtc::now();
        kprintln!(
            "{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02} ({}{})",
            match src {
                rtc::Source::Lse => "LSE crystal",
                rtc::Source::Lsi => "LSI, ~1% off",
            },
            if kept { ", kept across reset" } else { ", freshly started" }
        );
    });

    /// Milliseconds between feeds; 0 = not armed (or deliberately
    /// starved via `wdg bite`).
    static WDG_PERIOD_MS: AtomicU32 = AtomicU32::new(0);

    #[task(name = "wdg-feed", prio = 1, stack = 2048, on = Placement::core(0))]
    fn wdg_feeder(_: usize) {
        loop {
            sched::sleep_ms(250);
            if WDG_PERIOD_MS.load(Ordering::Relaxed) != 0 {
                iwdg::feed();
            }
        }
    }

    thyra_cmd::command!("wdg", "wdg <1..32>|bite: IWDG1 (unstoppable by design)", |args| {
        if task::current_core().0 != 0 {
            return kprintln!("IWDG1 is the console core's watchdog; run this there");
        }
        match args.trim() {
            "bite" => {
                if WDG_PERIOD_MS.swap(0, Ordering::AcqRel) == 0 {
                    return kprintln!("watchdog not armed (wdg <seconds> first)");
                }
                kprintln!("feeder stopped: reset within the timeout, check `resetcause` after");
            }
            s => match s.parse::<u32>() {
                Ok(sec @ 1..=32) => {
                    iwdg::start(sec * 1000);
                    WDG_PERIOD_MS.store(sec * 1000, Ordering::Release);
                    kprintln!(
                        "IWDG1 armed: {sec} s timeout, feeder task keeps it fed; \
                         `wdg bite` lets it bite (there is no disarming)"
                    );
                }
                _ => kprintln!("usage: wdg <seconds 1..32> | wdg bite"),
            },
        }
    });

    thyra_cmd::command!("resetcause", "why the SoC last reset; `resetcause clear`", |args| {
        const FLAGS: [(u32, &str); 14] = [
            (22, "pin reset"),
            (23, "power-on"),
            (21, "brown-out"),
            (24, "software (M7)"),
            (25, "software (M4)"),
            (26, "IWDG1"),
            (27, "IWDG2"),
            (28, "WWDG1"),
            (29, "WWDG2"),
            (30, "low-power fault"),
            (17, "M7 core"),
            (18, "M4 core"),
            (19, "D1 domain exit"),
            (20, "D2 domain exit"),
        ];
        // SAFETY: read-only status register; the clear writes one
        // documented bit (RMVF).
        let rsr = unsafe { core::ptr::read_volatile(rcc::RSR as *const u32) };
        if args.trim() == "clear" {
            unsafe { core::ptr::write_volatile(rcc::RSR as *mut u32, rsr | (1 << 16)) };
            return kprintln!("reset flags cleared");
        }
        let mut any = false;
        for (bit, name) in FLAGS {
            if rsr & (1 << bit) != 0 {
                kprintln!("  {name}");
                any = true;
            }
        }
        if !any {
            kprintln!("no reset flags set (cleared since boot)");
        }
    });

    thyra_cmd::command!("hsem", "hsem [take|release <0..31>]: hardware semaphores", |args| {
        let mut w = args.split_whitespace();
        match (w.next(), w.next().and_then(|s| s.parse::<usize>().ok())) {
            (None, _) => {
                let mut held = 0;
                for i in 0..hsem::COUNT {
                    if let Some(h) = hsem::holder(i) {
                        kprintln!("  sem {i}: held by {}", hsem::master_name(h));
                        held += 1;
                    }
                }
                if held == 0 {
                    kprintln!("all {} semaphores free (this core: {})", hsem::COUNT, hsem::self_name());
                }
            }
            (Some("take"), Some(n)) if n < hsem::COUNT => match hsem::try_take(n) {
                true => kprintln!("sem {n}: taken by {}", hsem::self_name()),
                false => kprintln!(
                    "sem {n}: busy (held by {})",
                    hsem::holder(n).map(hsem::master_name).unwrap_or("nobody?")
                ),
            },
            (Some("release"), Some(n)) if n < hsem::COUNT => {
                hsem::release(n);
                match hsem::holder(n) {
                    None => kprintln!("sem {n}: free"),
                    Some(h) => kprintln!("sem {n}: still held by {} (not ours to release)", hsem::master_name(h)),
                }
            }
            _ => kprintln!("usage: hsem [take|release <0..31>]"),
        }
    });


    // ---- peer core lifecycle -----------------------------------------------
    // The gate policy is this board's: the M7 owns whether the M4 runs.
    // `stop` closes the gate and restarts the peer into it; `start`
    // opens it; `restart` cycles a running peer into a fresh kernel.

    fn gate_slot() -> Option<*mut u32> {
        thyra_kernel::ipc::shared_region().map(|base| (base + board::CORE_GATE_OFF) as *mut u32)
    }

    thyra_cmd::command!("core", "core [start|stop|restart]: peer core lifecycle", |args| {
        let Some(gate) = gate_slot() else {
            return kprintln!("no peer core on this target");
        };
        let open = unsafe { core::ptr::read_volatile(gate) } == board::CORE_GATE_RUN;
        match args.trim() {
            "" => kprintln!(
                "gate {}; probe says {}",
                if open { "open (c1 may run)" } else { "held (c1 parked)" },
                match thyra_platform::probe_peer(1) {
                    Some(thyra_shell::PeerState::Answering { .. }) => "answering",
                    Some(thyra_shell::PeerState::Silent) => "silent",
                    None => "n/a",
                }
            ),
            "start" => {
                if open {
                    return kprintln!("gate already open; `core restart` to cycle it");
                }
                unsafe { core::ptr::write_volatile(gate, board::CORE_GATE_RUN) };
                kprintln!("gate opened; c1 boots (banner follows via the log ring)");
            }
            "stop" => {
                unsafe { core::ptr::write_volatile(gate, 0) };
                match thyra_platform::ctl_ask(thyra_platform::comm::OP_RESTART, 0) {
                    Some(r) if r.status == thyra_platform::comm::ST_OK => {
                        kprintln!("c1 restarting into a held gate: stopped")
                    }
                    _ => kprintln!("gate held, but c1 did not answer (it stays as it is)"),
                }
            }
            "restart" => {
                unsafe { core::ptr::write_volatile(gate, board::CORE_GATE_RUN) };
                match thyra_platform::ctl_ask(thyra_platform::comm::OP_RESTART, 0) {
                    Some(r) if r.status == thyra_platform::comm::ST_OK => {
                        kprintln!("c1 restarting (fresh kernel, gate open)")
                    }
                    _ => kprintln!("c1 did not answer"),
                }
            }
            _ => kprintln!("usage: core [start|stop|restart]"),
        }
    });

    fn sdram_up() {
        static UP: AtomicBool = AtomicBool::new(false);
        if !UP.swap(true, Ordering::AcqRel) {
            // >= 100 us of device power-up: one tick is 10 ms, plenty.
            fmc::init_sdram_bank2(&board::SDRAM_PINS, || thyra_kernel::sched::sleep(1));
            kprintln!(
                "sdram: bank 2 up, {} MB at {:#x} (MT48LC4M32B2, 16-bit, SDCLK 100 MHz)",
                board::SDRAM.len >> 20,
                board::SDRAM.base
            );
        }
    }

    thyra_cmd::command!("sdram", "bring up the FMC SDRAM and pattern-test it", |arg| {
        sdram_up();
        // Quick pass by default: first 64 KB. `sdram full` sweeps all
        // 8 MB, which also spans every row the refresh timer must keep
        // alive (~2 s of bus traffic).
        let len = if arg.trim() == "full" { board::SDRAM.len } else { 0x1_0000 };
        let words = len / 4;
        let base = board::SDRAM.base as *mut u32;
        // Address-tag pattern and its inverse: catches stuck data bits,
        // shorted/open address lines, and aliasing (an address line
        // that does not reach the chip folds the space onto itself,
        // and the tag read back names the alias).
        let mut bad = 0usize;
        let mut first: Option<(usize, u32, u32)> = None;
        for pass in 0..2u32 {
            let xor = if pass == 0 { 0 } else { 0xFFFF_FFFF };
            for i in 0..words {
                // SAFETY: the board tree declares this region as the
                // SDRAM aperture; nothing else lives there.
                unsafe { base.add(i).write_volatile((i as u32) ^ xor) };
            }
            for i in 0..words {
                let want = (i as u32) ^ xor;
                let got = unsafe { base.add(i).read_volatile() };
                if got != want {
                    bad += 1;
                    if first.is_none() {
                        first = Some((i * 4, want, got));
                    }
                }
            }
        }
        match first {
            None => kprintln!("sdram: {words} words x2 passes clean: PASS"),
            Some((off, want, got)) => kprintln!(
                "sdram: {bad} bad words; first at +{off:#x}: wrote {want:#010x}, read {got:#010x}: FAIL"
            ),
        }
    });

    thyra_cmd::command!("gui", "touch demo: thyra-gui widgets on the panel (EXIT ends it)", |_| {
        use thyra_drivers::ft5336;
        use thyra_gui::{ui, Color, Rect, Surface};

        /// DMA2D as the library framebuffer's fill hook: called once
        /// per rectangle, so its debug-build home costs nothing.
        fn dma2d_fill(dst: usize, pitch_px: u32, w: u32, h: u32, c: u16) -> bool {
            dma2d::fill_rgb565(dst, pitch_px, w, h, c)
        }

        use thyra_gui::text::TextRenderer;
        use thyra_gui::ttf::Font;
        use thyra_gui::ui::{ListState, TextBox};

        /// IBM Plex Sans Regular (OFL 1.1; see NOTICE and
        /// gui/assets/OFL.txt). 200 KB of flash buys real typography.
        static PLEX: &[u8] = include_bytes!("../../subsys/gui/assets/IBMPlexSans-Regular.ttf");
        /// The glyph cache's pristine image, kept in flash; the live
        /// copy works out of GUI_SRAM (AXI): too big for a stack, and
        /// DTCM could no longer afford it as a static once the shell
        /// stack grew for the filesystem write paths.
        static RENDERER_INIT: TextRenderer = TextRenderer::new();
        const _: () = assert!(core::mem::size_of::<TextRenderer>() <= 0x10000);
        static SEEDED: AtomicBool = AtomicBool::new(false);

        let Some(front) = lcd_up() else {
            return kprintln!("gui: display init failed");
        };
        let Some(font) = Font::parse(PLEX) else {
            return kprintln!("gui: embedded font failed to parse");
        };
        let (w, h) = (board::LCD_WIDTH, board::LCD_HEIGHT);
        let mut bus = i2c4_up();
        if !matches!(ft5336::probe(&mut bus), Ok(true)) {
            return kprintln!("gui: no touch controller");
        }

        // IBM Carbon light, with Carbon's categorical palette for the
        // charts (purple 70, cyan 50, teal 70).
        let theme = ui::Theme::carbon_light();
        const CARBON_BLUE: Color = Color::rgb(0x0F, 0x62, 0xFE);
        const CARBON_PURPLE: Color = Color::rgb(0x69, 0x29, 0xC4);
        const CARBON_CYAN: Color = Color::rgb(0x11, 0x92, 0xE8);
        const CARBON_TEAL: Color = Color::rgb(0x00, 0x5D, 0x5D);
        const CARBON_MAGENTA: Color = Color::rgb(0xEE, 0x53, 0x96);
        let mut state = ui::UiState::new();
        // SAFETY: GUI_SRAM is this renderer's dedicated region (board
        // tree), referenced nowhere else; the shell runs commands one
        // at a time. Seeded by a flash-to-AXI copy, never through the
        // stack (the value is ~50 KiB).
        let renderer = unsafe {
            let p = board::GUI_SRAM.base as *mut TextRenderer;
            if !SEEDED.swap(true, Ordering::AcqRel) {
                core::ptr::copy_nonoverlapping(&RENDERER_INIT, p, 1);
            }
            &mut *p
        };
        let mut pts = [ft5336::Point::default(); ft5336::MAX_TOUCH];
        let mut taps = 0u32;
        let mut tb: TextBox<20> = TextBox::new();
        let mut ls = ListState::new();
        let mut kb_open = false;
        // Pie sprite in the third SDRAM slot; see the blit below.
        const PIE_R: u32 = 52;
        const PIE_D: u32 = 2 * PIE_R + 1;
        // SAFETY: slot 3 of the SDRAM aperture, display path only.
        let mut pie_sprite = unsafe {
            thyra_gui::Rgb565Fb::new((front + 2 * FB_SLOT) as *mut u16, PIE_D, PIE_D)
        };
        let mut pie_sel: Option<u32> = None;
        const ITEMS: [&str; 7] = [
            "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf",
        ];
        // Frame clock for the fps readout (shared with the `now` cmd).
        static TIM_INIT: AtomicBool = AtomicBool::new(false);
        if !TIM_INIT.swap(true, Ordering::AcqRel) {
            tim::micros_init();
        }
        struct Buf([u8; 24], usize);
        impl core::fmt::Write for Buf {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                for &b in s.as_bytes() {
                    if self.1 < self.0.len() {
                        self.0[self.1] = b;
                        self.1 += 1;
                    }
                }
                Ok(())
            }
        }
        let mut fps = 0u32;
        let mut frame_n = 0u32;
        let mut window_us = 0u32;
        let mut t_last = tim::micros();

        // SAFETY: the two framebuffer slots at the base of the SDRAM
        // aperture belong to the display path alone.
        let mut drawing =
            unsafe { thyra_gui::Rgb565Fb::new((front + FB_SLOT) as *mut u16, w, h) };
        drawing.accel_fill = Some(dma2d_fill);
        let mut shown = front;
        // Runs until EXIT; the cap only rescues the shell if the
        // touch path ever dies under it.
        let deadline = timer::ticks().wrapping_add(60_000); // 10 min
        loop {
            if (timer::ticks().wrapping_sub(deadline) as i32) >= 0 {
                break;
            }
            let t_now = tim::micros();
            window_us = window_us.wrapping_add(t_now.wrapping_sub(t_last));
            t_last = t_now;
            frame_n += 1;
            if frame_n == 8 {
                // Rounded average over the window.
                fps = (8_000_000 + window_us / 2) / window_us.max(1);
                frame_n = 0;
                window_us = 0;
            }
            // Touch, oriented per the board tree: the FT5336 sits
            // rotated relative to the panel, so swap first, then
            // mirror whichever axes the tree says.
            let touch = match ft5336::touches(&mut bus, &mut pts) {
                Ok(n) if n > 0 => {
                    let (mut x, mut y) = (pts[0].x as i32, pts[0].y as i32);
                    if board::TOUCH_SWAP_XY != 0 {
                        core::mem::swap(&mut x, &mut y);
                    }
                    if board::TOUCH_FLIP_X != 0 {
                        x = w as i32 - 1 - x;
                    }
                    if board::TOUCH_FLIP_Y != 0 {
                        y = h as i32 - 1 - y;
                    }
                    Some((x, y))
                }
                Ok(_) => None,
                Err(e) => return kprintln!("gui: touch bus error {e:?}"),
            };
            let fb_base = drawing.base_addr();
            let mut f = state.frame_with_font(&mut drawing, touch, renderer, font);
            f.surf.fill_rect(Rect::new(0, 0, w, h), theme.background);
            f.label(12, 2, "ThyraOS", 26, theme.accent);
            f.label(12, 34, "rasterized on the M7", 13, theme.text);
            {
                use core::fmt::Write;
                let mut b = Buf([0; 24], 0);
                let _ = write!(b, "{fps} fps");
                let s = core::str::from_utf8(&b.0[..b.1]).unwrap_or("?");
                let tw = f.text_w(s, 14);
                f.label(w as i32 - 12 - tw as i32, 12, s, 14, theme.accent);
            }

            // Text box; tapping it opens the on-screen keyboard.
            if f.textbox(Rect::new(12, 58, 210, 30), &tb, kb_open, &theme) {
                kb_open = true;
            }

            // List: selection feeds the pie below.
            f.list(Rect::new(250, 40, 218, 100), &ITEMS, &mut ls, 25, &theme);
            let sel = ls.selected.unwrap_or(0) as u32;

            // Line chart: two sines sliding at different speeds (a
            // 1/256-turn step every 2 and every 7 ticks), so their
            // crossings drift: interference on a 2.1-inch stage.
            let t = timer::ticks();
            let mut wave_a = [0i32; 48];
            let mut wave_b = [0i32; 48];
            for i in 0..48u32 {
                wave_a[i as usize] = ui::sin_turn(i * 8 + t / 2);
                wave_b[i as usize] = ui::sin_turn(i * 8 + t / 7);
            }
            f.line_chart(
                Rect::new(12, 118, 210, 88),
                &[(&wave_a, CARBON_BLUE), (&wave_b, CARBON_MAGENTA)],
                &theme,
            );

            // Pie: rendered into an offscreen sprite only when the
            // selection changes (it is the priciest draw at ~7 ms),
            // DMA2D-blitted into the frame otherwise.
            if pie_sel != Some(sel) {
                pie_sprite.fill_rect(
                    Rect::new(0, 0, PIE_D, PIE_D),
                    theme.background,
                );
                ui::draw_pie(
                    &mut pie_sprite,
                    PIE_R as i32,
                    PIE_R as i32,
                    PIE_R,
                    &[(2 + sel, CARBON_PURPLE), (3, CARBON_CYAN), (4, CARBON_TEAL)],
                );
                pie_sel = Some(sel);
            }
            let pie_dst = fb_base + ((200 - PIE_R as usize) * w as usize + (330 - PIE_R as usize)) * 2;
            dma2d::copy_rgb565(pie_sprite.base_addr(), PIE_D, pie_dst, w, PIE_D, PIE_D);

            let quit = f.button(Rect::new(12, h as i32 - 52, 100, 40), "EXIT", &theme);

            // Keyboard overlay on top of the lower half while open.
            if kb_open {
                let before = tb.as_str().len();
                if f.keyboard(Rect::new(110, 116, 358, 150), &mut tb, &theme) {
                    kb_open = false;
                }
                if tb.as_str().len() != before {
                    taps += 1;
                }
            }

            if let Some((x, y)) = f.touch() {
                f.surf.fill_rect(Rect::new(x - 3, y - 3, 7, 7), Color::MAGENTA);
            }

            // Flip: show what was just drawn, then WAIT until the
            // vblank consumed it before touching the other buffer:
            // it is still being scanned until then, and painting it
            // early is exactly the flicker this loop once had. The
            // wait also paces the loop to the panel's refresh.
            let drawn = drawing.base_addr();
            ltdc::set_framebuffer(drawn);
            ltdc::wait_flip(sched::yield_now);
            // SAFETY: `shown` is the other framebuffer slot, now
            // provably off-screen.
            unsafe { drawing.set_base(shown as *mut u16) };
            shown = drawn;
            if quit {
                break;
            }
        }
        ltdc::set_framebuffer(front);
        kprintln!(
            "gui: {taps} key tap(s), textbox \"{}\", selected {:?}: {}",
            tb.as_str(),
            ls.selected,
            if taps > 0 { "PASS" } else { "ran; no taps seen" }
        );
    });

    thyra_cmd::command!("touch", "poll the FT5336: prints touches for 10 s", |_| {
        use thyra_drivers::ft5336;
        let mut bus = i2c4_up();
        match ft5336::probe(&mut bus) {
            Err(e) => return kprintln!("touch: bus error {e:?}: FAIL"),
            Ok(false) => return kprintln!("touch: chip id mismatch at {:#04x}: FAIL", ft5336::ADDR),
            Ok(true) => kprintln!("touch: FT5336 answered with its id; touch the glass..."),
        }
        let mut pts = [ft5336::Point::default(); ft5336::MAX_TOUCH];
        let mut last = 0usize;
        let mut seen = 0u32;
        let deadline = timer::ticks().wrapping_add(1000); // 10 s
        while (timer::ticks().wrapping_sub(deadline) as i32) < 0 {
            match ft5336::touches(&mut bus, &mut pts) {
                Ok(n) => {
                    if n != last {
                        if n > 0 {
                            seen += 1;
                            for p in pts.iter().take(n) {
                                kprintln!("  {n} down: ({}, {})", p.x, p.y);
                            }
                        }
                        last = n;
                    }
                }
                Err(e) => return kprintln!("touch: bus error mid-poll {e:?}: FAIL"),
            }
            sched::sleep(3);
        }
        kprintln!(
            "touch: {seen} touch event(s) in 10 s: {}",
            if seen > 0 { "PASS" } else { "no finger seen (id PASS, contact unproven)" }
        );
    });

    /// Front framebuffer at the base of SDRAM, back buffer one
    /// 256 KB slot up (a 480x272 RGB565 frame is 255 KB).
    const FB_SLOT: usize = 0x4_0000;

    /// SDRAM + panel up once; returns the front framebuffer address,
    /// or None if the pixel PLL never locked.
    fn lcd_up() -> Option<usize> {
        static UP: AtomicBool = AtomicBool::new(false);
        sdram_up();
        let fb = board::SDRAM.base;
        let (w, h) = (board::LCD_WIDTH, board::LCD_HEIGHT);
        if !UP.swap(true, Ordering::AcqRel) {
            let t = ltdc::Timings {
                width: w,
                height: h,
                hsync: board::LCD_HSYNC,
                hbp: board::LCD_HBP,
                hfp: board::LCD_HFP,
                vsync: board::LCD_VSYNC,
                vbp: board::LCD_VBP,
                vfp: board::LCD_VFP,
            };
            // Blank the framebuffer BEFORE scan-out starts, or one
            // frame of SDRAM power-up noise flashes on the glass.
            for i in 0..(w * h) as usize {
                unsafe { (fb as *mut u16).add(i).write_volatile(0) };
            }
            if !ltdc::init_rgb565(&board::LTDC_PINS, board::LCD_DISP, &t, fb) {
                UP.store(false, Ordering::Release);
                return None;
            }
        }
        Some(fb)
    }

    thyra_cmd::command!("lcd", "light the panel: DMA2D color bars + scan check", |_| {
        let (w, h) = (board::LCD_WIDTH, board::LCD_HEIGHT);
        let Some(fb) = lcd_up() else {
            return kprintln!("lcd: PLL3 never locked: FAIL");
        };
        // The demo may have flipped to the back buffer; come home.
        ltdc::set_framebuffer(fb);
        // Classic eight bars, painted by the blitter.
        const BARS: [u16; 8] = [
            0xFFFF, 0xFFE0, 0x07FF, 0x07E0, 0xF81F, 0xF800, 0x001F, 0x0000,
        ];
        let bar = w / 8;
        let mut blit_ok = true;
        for (i, c) in BARS.iter().enumerate() {
            blit_ok &= dma2d::fill_rgb565(fb + i * bar as usize * 2, w, bar, h, *c);
        }
        // The proof without eyes: the raster line counter must move
        // between two samples a tick apart, and the FIFO must not
        // have underrun (SDRAM keeping up with scan-out).
        let a = ltdc::line_counter();
        thyra_kernel::sched::sleep(1);
        let b = ltdc::line_counter();
        let scanning = a != b;
        let under = ltdc::underrun();
        kprintln!(
            "lcd: bars {}, scan {a}->{b} {}, underrun {}: {}",
            if blit_ok { "drawn" } else { "DMA2D timeout" },
            if scanning { "moving" } else { "STUCK" },
            under,
            if blit_ok && scanning && !under { "PASS" } else { "FAIL" }
        );
    });

    thyra_cmd::command!("flashid", "JEDEC id of the QSPI NOR flash", |_| {
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            for p in [board::QSPI_CLK, board::QSPI_NCS, board::QSPI_BK1_IO0, board::QSPI_BK1_IO1] {
                let pin = gpio::Pin::from_ref(p);
                pin.very_high_speed(); // same slew requirement as the eMMC CK
                pin.into_alternate(p.af);
            }
        }
        let mut id = [0u8; 3];
        if !quadspi::read_command(0x9E, &mut id) {
            return kprintln!("qspi: no response");
        }
        let vendor = match id[0] {
            0x20 => " (Micron)",
            0xC2 => " (Macronix)",
            0xEF => " (Winbond)",
            _ => "",
        };
        // 00 or FF means a floating bus, not a device.
        let plausible = id[0] != 0x00 && id[0] != 0xFF;
        kprintln!(
            "jedec id {:02x} {:02x} {:02x}{vendor}; a real device answered: {}",
            id[0],
            id[1],
            id[2],
            if plausible { "PASS" } else { "FAIL" }
        );
    });

    /// Route MDIO/MDC once and hand out the station-management bus.
    fn mdio_up() -> eth::Mdio {
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            for p in [board::ETH_MDIO, board::ETH_MDC] {
                gpio::Pin::from_ref(p).into_alternate(p.af);
            }
        }
        eth::Mdio::new()
    }

    thyra_cmd::command!("eth", "PHY over MDIO: id, link, negotiated mode", |_| {
        use thyra_drivers::phy;
        let mut mdio = mdio_up();
        let Some(addr) = phy::find(&mut mdio, board::ETH_PHY_ADDR) else {
            return kprintln!("eth: no PHY answered on MDIO addresses 0..31: FAIL");
        };
        let (id1, id2) = phy::id(&mut mdio, addr);
        kprintln!(
            "phy addr {addr}, id {id1:04x}:{id2:04x}{} rev {}",
            phy::known_name(id1, id2),
            id2 & 0xF
        );

        // Autonegotiation restarts on plug-in; give it a moment when it
        // is still running (a full negotiation takes ~2 s from cold).
        for _ in 0..30 {
            if phy::bmsr(&mut mdio, addr) & phy::BMSR_ANEG_DONE != 0 {
                break;
            }
            sched::sleep_ms(100);
        }
        // The link bit latches low across drops; read again for now.
        let bmsr = phy::bmsr(&mut mdio, addr);
        if bmsr & phy::BMSR_REMOTE_FAULT != 0 {
            kprintln!("link partner reports remote fault");
        }
        if bmsr & phy::BMSR_LINK == 0 {
            return kprintln!("no link (bmsr {bmsr:04x}); is the cable in? FAIL");
        }
        if bmsr & phy::BMSR_ANEG_DONE == 0 {
            return kprintln!("link up, autonegotiation still running (bmsr {bmsr:04x})");
        }
        let (speed100, full_duplex) = phy::negotiated(&mut mdio, addr);
        kprintln!(
            "link up, {} Mb/s {} duplex: PASS",
            if speed100 { 100 } else { 10 },
            if full_duplex { "full" } else { "half" }
        );
    });
}
