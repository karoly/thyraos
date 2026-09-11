//! `top` for ThyraOS, as a loadable app: a full-screen ANSI monitor
//! showing every core of the SoC with its cluster, clock and CPU load,
//! and under each core its thread table (CPU share diffed from the
//! kernels' tick sampling, stack high-water, state, priority). The
//! local core's rows come from `thread_info`; every other core's come
//! from `peer_thread_info`, which the kernel serves through whatever
//! transport the board wired (shared-SRAM channels on the H745). Runs
//! until `q`; everything it knows arrived through the ABI table.

#![no_std]
#![no_main]

use core::fmt::Write;

use thyra_api::{AbiThreadInfo, Api, ThyraApi};

const ROWS: usize = 16;
const MAX_CORES: usize = 4;
const REFRESH_MS: u32 = 500;

/// One frame of output, printed in a single API call to keep the
/// console update atomic-ish. Static: it outgrew the app stack.
struct Frame {
    buf: [u8; 4096],
    len: usize,
}

static mut FRAME: Frame = Frame { buf: [0; 4096], len: 0 };

impl core::fmt::Write for Frame {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let b = s.as_bytes();
        let n = b.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&b[..n]);
        self.len += n;
        Ok(())
    }
}

impl Frame {
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

/// A ten-cell block bar for a per-mille value.
fn bar(f: &mut Frame, permille: u32) {
    let cells = (permille.min(1000) + 50) / 100;
    for i in 0..10u32 {
        let _ = f.write_str(if i < cells { "\u{2588}" } else { "\u{2591}" });
    }
}

/// Uptime in the two most significant units: "42 s", "5 m 42 s",
/// "3 h 05 m", "2 d 03 h".
fn write_uptime(f: &mut Frame, secs: u32) {
    let (d, h, m, s) = (secs / 86_400, (secs / 3_600) % 24, (secs / 60) % 60, secs % 60);
    let _ = match (d, h, m) {
        (0, 0, 0) => write!(f, "{s} s"),
        (0, 0, _) => write!(f, "{m} m {s:02} s"),
        (0, _, _) => write!(f, "{h} h {m:02} m"),
        _ => write!(f, "{d} d {h:02} h"),
    };
}

fn state_str(s: u32) -> &'static str {
    match s {
        0 => "rdy",
        1 => "RUN",
        2 => "slp",
        3 => "blk",
        4 => "end",
        _ => "?  ",
    }
}

fn row(f: &mut Frame, i: usize, t: &AbiThreadInfo, share_pm: u32) {
    let _ = write!(
        f,
        "{:>3} {:<17} {}  {:>3}   ",
        i,
        t.name(),
        state_str(t.state),
        t.prio
    );
    bar(f, share_pm);
    let _ = write!(f, " {:>3}.{} %   ", share_pm / 10, share_pm % 10);
    if t.stack_len > 0 {
        bar(f, t.stack_used * 1000 / t.stack_len);
        let _ = write!(f, " {}/{}", t.stack_used, t.stack_len);
    } else {
        let _ = f.write_str("(boot stack)");
    }
    let _ = f.write_str("\x1b[K\r\n");
}

// The loader passes a table it owns and keeps alive for the
// program's life; that is the entry point's contract, and the
// pointer is checked below before anything is read through it.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn app_main(raw: *const ThyraApi) -> i32 {
    // SAFETY: the loader passes the kernel's live table.
    let Ok(api) = (unsafe { Api::from_raw(raw) }) else {
        return 1;
    };
    let sys = api.sys_info();
    let hz = sys.tick_hz.max(1);
    let slots = (sys.max_threads as usize).min(ROWS);

    // Previous run_ticks per (core slot, thread slot), for the diffs.
    // Remote shares diff against the LOCAL frame interval: same tick
    // rate on every core of the boards this runs on today.
    let mut prev_run = [[0u32; ROWS]; MAX_CORES];
    let mut prev_ticks = sys.ticks;
    api.print("\x1b[2J\x1b[?25l"); // clear once, hide the cursor

    loop {
        // q (or ESC / ctrl-c) restores the terminal and exits.
        while let Some(k) = api.key() {
            if matches!(k, b'q' | b'Q' | 0x1b | 0x03) {
                api.print("\x1b[?25h\x1b[2J\x1b[Htop: bye\n");
                return 0;
            }
        }

        let now = api.sys_info().ticks;
        let dt = now.wrapping_sub(prev_ticks).max(1);
        prev_ticks = now;

        // SAFETY: single-threaded app; one frame at a time.
        let f = unsafe { &mut *core::ptr::addr_of_mut!(FRAME) };
        f.len = 0;
        let _ = f.write_str("\x1b[H");
        let _ = f.write_str("thyra-top   up ");
        write_uptime(f, now / hz);
        let _ = f.write_str("   q quits\x1b[K\r\n");

        for cslot in 0..MAX_CORES as u32 {
            let Some(core) = api.core_info(cslot) else { break };
            let this = core.is_self != 0;

            // Snapshot the core's table first, render second.
            let mut infos: [Option<AbiThreadInfo>; ROWS] = [None; ROWS];
            let mut reachable = true;
            for i in 0..slots {
                let t = if this {
                    api.thread_info(i as u32)
                } else {
                    match api.peer_thread_info(core.id, i as u32) {
                        Ok(t) => t,
                        Err(()) => {
                            reachable = false;
                            break;
                        }
                    }
                };
                infos[i] = t;
            }

            let mut share = [0u32; ROWS];
            let mut idle_pm = 0u32;
            let prev = &mut prev_run[cslot as usize];
            for i in 0..slots {
                if let Some(t) = &infos[i] {
                    let d = t.run_ticks.wrapping_sub(prev[i]).min(dt);
                    prev[i] = t.run_ticks;
                    share[i] = d * 1000 / dt;
                    if i == 0 {
                        // Slot 0 is that kernel's idle thread: it feeds
                        // the core's load figure, earns no row.
                        idle_pm = share[i];
                    }
                }
            }
            let busy_pm = if reachable { 1000 - idle_pm.min(1000) } else { 0 };

            let _ = f.write_str("\x1b[K\r\n");
            let _ = write!(f, "c{} {:<6} {:<9}", core.id, core.name(), core.arch());
            if core.cluster != u32::MAX {
                let _ = write!(f, " cluster {}", core.cluster);
            }
            if core.mhz > 0 {
                let _ = write!(f, " {:>4} MHz", core.mhz);
            }
            if this {
                let _ = f.write_str("  [this core]");
            }
            if !reachable {
                let _ = f.write_str("   not answering (stopped?)\x1b[K\r\n");
                continue;
            }
            let _ = f.write_str("   cpu ");
            bar(f, busy_pm);
            let _ = write!(f, " {:>3}.{} %\x1b[K\r\n", busy_pm / 10, busy_pm % 10);
            let _ = f.write_str(" id name              st  pri   cpu               stack\x1b[K\r\n");
            for i in 1..slots {
                if let Some(t) = &infos[i] {
                    row(f, i, t, share[i]);
                }
            }
        }
        let _ = f.write_str("\x1b[J"); // clear anything below
        api.print(f.as_str());

        api.sleep_ms(REFRESH_MS);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
