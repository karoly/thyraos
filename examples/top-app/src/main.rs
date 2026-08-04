//! `top` for ThyraOS, as a loadable app: a full-screen ANSI monitor
//! showing every thread with its CPU share (diffed from the kernel's
//! tick sampling), stack high-water bar, state and priority. Runs in
//! the foreground until `q`; everything it knows arrived through the
//! ABI table.

#![no_std]
#![no_main]

use core::fmt::Write;

use thyra_api::{AbiThreadInfo, Api, ThyraApi};

const ROWS: usize = 16;
const REFRESH_MS: u32 = 500;

/// One frame of output, printed in a single API call to keep the
/// console update atomic-ish.
struct Frame {
    buf: [u8; 3072],
    len: usize,
}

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

#[no_mangle]
pub extern "C" fn app_main(raw: *const ThyraApi) {
    // SAFETY: the loader passes the kernel's live table.
    let Ok(api) = (unsafe { Api::from_raw(raw) }) else {
        return;
    };
    let sys = api.sys_info();
    let hz = sys.tick_hz.max(1);
    let slots = (sys.max_threads as usize).min(ROWS);

    let mut prev_run = [0u32; ROWS];
    let mut prev_ticks = sys.ticks;
    api.print("\x1b[2J\x1b[?25l"); // clear once, hide the cursor

    loop {
        // q (or ESC / ctrl-c) restores the terminal and exits.
        while let Some(k) = api.key() {
            if matches!(k, b'q' | b'Q' | 0x1b | 0x03) {
                api.print("\x1b[?25h\x1b[2J\x1b[Htop: bye\n");
                return;
            }
        }

        let now = api.sys_info().ticks;
        let dt = now.wrapping_sub(prev_ticks).max(1);
        prev_ticks = now;

        // Snapshot first, render second.
        let mut infos: [Option<AbiThreadInfo>; ROWS] = [None; ROWS];
        let mut share = [0u32; ROWS]; // per-mille of the interval
        let mut live = 0u32;
        let mut idle_pm = 0u32;
        for i in 0..slots {
            if let Some(t) = api.thread_info(i as u32) {
                let d = t.run_ticks.wrapping_sub(prev_run[i]).min(dt);
                prev_run[i] = t.run_ticks;
                share[i] = d * 1000 / dt;
                if i == 0 {
                    // Slot 0 is the idle thread: it feeds the total-CPU
                    // figure but earns no row of its own.
                    idle_pm = share[i];
                    continue;
                }
                live += 1;
                infos[i] = Some(t);
            }
        }
        let busy_pm = 1000 - idle_pm.min(1000);

        let mut f = Frame { buf: [0; 3072], len: 0 };
        let _ = f.write_str("\x1b[H");
        let up = now / hz;
        let _ = write!(f, "thyra-top   up {:>4} s   cpu ", up);
        bar(&mut f, busy_pm);
        let _ = write!(
            f,
            " {:>3}.{} %   threads {live}   q quits\x1b[K\r\n\x1b[K\r\n",
            busy_pm / 10,
            busy_pm % 10
        );
        let _ = write!(
            f,
            " id name              st  pri   cpu               stack\x1b[K\r\n"
        );
        for i in 0..slots {
            let Some(t) = &infos[i] else { continue };
            let _ = write!(
                f,
                "{:>3} {:<17} {}  {:>3}   ",
                i,
                t.name(),
                state_str(t.state),
                t.prio
            );
            bar(&mut f, share[i]);
            let _ = write!(f, " {:>3}.{} %   ", share[i] / 10, share[i] % 10);
            if t.stack_len > 0 {
                bar(&mut f, t.stack_used * 1000 / t.stack_len);
                let _ = write!(f, " {}/{}", t.stack_used, t.stack_len);
            } else {
                let _ = f.write_str("(boot stack)");
            }
            let _ = f.write_str("\x1b[K\r\n");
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
