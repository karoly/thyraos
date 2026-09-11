//! `ps`: the thread table, of every core this image can reach.
//!
//! The interesting part is that a program can do this at all. The
//! builtin gets the every-core view from a hook the AMP transport
//! registers with the shell; a program has no hooks, so it works it out
//! from the core table.
//!
//! What it has to work out is which cores share this kernel and which
//! run their own. A cluster is that line: every core in this kernel's
//! cluster is scheduled by it and appears in the one thread table, with
//! `thread_core` saying which of them a thread is on. A core in another
//! cluster is a separate kernel, and its table comes over the board's
//! transport through `peer_thread_info`. Getting this wrong is visible:
//! probing a sibling SMP core as though it were a peer reports three of
//! the four cores "not answering" while their threads are listed right
//! above.
//!
//! A peer with no transport says so rather than being left out
//! silently, because a core that cannot be asked and a core with
//! nothing on it are different facts.
//!
//! The layout matches the builtin's column for column. Two spellings of
//! one table is exactly the drift this migration is supposed to avoid,
//! and the columns are the thing an operator reads by position.

#![no_std]
#![no_main]

use core::fmt::Write;
use thyra_api::{AbiCoreInfo, AbiThreadInfo, Api, ThreadState, ThyraApi};

/// Slots to walk. The kernel's table is this long at most; `sys_info`
/// says how long it really is.
const MAX_SLOTS: u32 = 64;
/// Cores to walk before giving up on the table having an end.
const MAX_CORES: u32 = 8;
/// What [`AbiCoreInfo::cluster`] holds for a core in no cluster.
const NO_CLUSTER: u32 = u32::MAX;

/// The base priority is printed only when it differs from the current
/// one, and after the last column rather than inside it: a thread whose
/// priority an inheritance has raised is the exception worth pointing
/// at, and "(base 255)" against every ordinary thread costs a column of
/// alignment to say nothing.
fn row(api: &Api, core: Option<u32>, id: u32, t: &AbiThreadInfo) {
    let mut c = [0u8; 8];
    let core = match core {
        Some(n) => {
            let _ = write!(Cell(&mut c, 0), "c{n}");
            cell_str(&c)
        }
        None => "-",
    };
    let mut s = [0u8; 24];
    let stack = if t.stack_len > 0 {
        let _ = write!(Cell(&mut s, 0), "{}/{}", t.stack_used, t.stack_len);
        cell_str(&s)
    } else {
        "-"
    };
    let state = ThreadState::from_code(t.state).label();
    let (name, prio, base) = (t.name(), t.prio, t.base_prio);
    let mut out = api.out();
    if prio == base {
        let _ = writeln!(out, "  {core:>4}  {id:>2}  {name:<20} {state:<9} {prio:>4}  {stack}");
    } else {
        let _ = writeln!(
            out,
            "  {core:>4}  {id:>2}  {name:<20} {state:<9} {prio:>4}  {stack:<12}  (base {base})"
        );
    }
}

/// A fixed buffer written through `write!`, for the two cells that are
/// either a number pair or a dash and must pad to the same width.
struct Cell<'a>(&'a mut [u8], usize);

impl Write for Cell<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(self.0.len() - self.1);
        self.0[self.1..self.1 + n].copy_from_slice(&s.as_bytes()[..n]);
        self.1 += n;
        Ok(())
    }
}

fn cell_str(b: &[u8]) -> &str {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    core::str::from_utf8(&b[..end]).unwrap_or("?")
}

/// The cluster this kernel runs in, or `None` for a core the board
/// placed in no cluster at all, which is a core on its own.
fn my_cluster(api: &Api) -> Option<u32> {
    for c in 0..MAX_CORES {
        match api.core_info(c) {
            Some(core) if core.is_self != 0 => {
                return (core.cluster != NO_CLUSTER).then_some(core.cluster)
            }
            Some(_) => continue,
            None => break,
        }
    }
    None
}

/// Whether this kernel schedules `core`, which is to say whether its
/// threads are already in the table printed above.
fn ours(core: &AbiCoreInfo, mine: Option<u32>) -> bool {
    match mine {
        // A core the board placed in no cluster shares its kernel with
        // nobody, so only itself is ours, and `is_self` covered that.
        None => false,
        Some(cl) => core.cluster == cl,
    }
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
    let slots = api.sys_info().max_threads.min(MAX_SLOTS);

    // Inverse video, so the row reads as a header and never as an
    // entry. Same escape the shell's tables use.
    let _ = writeln!(
        api.out(),
        "\x1b[7m  {:>4}  {:>2}  {:<20} {:<9} {:>4}  {:<10}\x1b[0m",
        "core",
        "id",
        "name",
        "state",
        "prio",
        "stack"
    );

    // This kernel's own threads first, once, however many cores it
    // schedules them across.
    for i in 0..slots {
        let Some(t) = api.thread_info(i) else { continue };
        // On one core every thread belongs to it, running or not. On
        // several, only a running thread is anywhere in particular,
        // which is what `thread_core` reports.
        row(&api, api.thread_core(i), i, &t);
    }

    // Then every core that is not one of ours, which means a kernel of
    // its own to ask.
    let mine = my_cluster(&api);
    for c in 0..MAX_CORES {
        let Some(core) = api.core_info(c) else { break };
        if core.is_self != 0 || ours(&core, mine) {
            continue;
        }
        let mut answered = false;
        for i in 0..slots {
            match api.peer_thread_info(core.id, i) {
                Ok(Some(t)) => {
                    answered = true;
                    row(&api, Some(core.id), i, &t);
                }
                Ok(None) => answered = true,
                Err(_) => break,
            }
        }
        if !answered {
            let _ = writeln!(api.out(), "  c{} {} (not answering)", core.id, core.name());
        }
    }
    0
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
