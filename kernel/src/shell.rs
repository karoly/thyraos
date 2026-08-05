//! The interactive console shell (cargo feature `shell`).
//!
//! Opt in from your application's manifest:
//! `thyra-kernel = { path = "../kernel", features = ["shell"] }`
//!
//! Commands self-register from any linked crate via [`crate::command!`]:
//!
//! ```ignore
//! thyra_kernel::command!("temp", "die temperature", |_args| {
//!     kprintln!("...");
//! });
//! ```
//!
//! Builtins: help, echo, uptime, ps (this core), free, kill, heartbeat,
//! overflow (stack-guard recovery test).

use crate::task::{ClusterId, CoreId, Placement, Task};
use crate::{console, kprint, kprintln, sched, timer};

/// A registered shell command (placed in the `.thyra_commands` linker
/// section by [`crate::command!`]).
#[repr(C)]
pub struct Command {
    pub name: &'static str,
    pub help: &'static str,
    /// Receives the rest of the line after the command word, trimmed.
    pub run: fn(&str),
}

/// Register a shell command from anywhere in the tree.
#[macro_export]
macro_rules! command {
    ($name:literal, $help:literal, $run:expr) => {
        const _: () = {
            #[link_section = ".thyra_commands"]
            #[used]
            static COMMAND: $crate::shell::Command = $crate::shell::Command {
                name: $name,
                help: $help,
                run: $run,
            };
        };
    };
}

fn registry() -> &'static [Command] {
    extern "C" {
        static __thyra_commands_start: u8;
        static __thyra_commands_end: u8;
    }
    unsafe {
        let start = core::ptr::addr_of!(__thyra_commands_start) as usize;
        let end = core::ptr::addr_of!(__thyra_commands_end) as usize;
        core::slice::from_raw_parts(
            start as *const Command,
            (end - start) / core::mem::size_of::<Command>(),
        )
    }
}

// ---- builtins --------------------------------------------------------------

command!("help", "list commands", |_| {
    kprintln!("commands:");
    for c in registry() {
        kprintln!("  {:<10} {}", c.name, c.help);
    }
});

command!("echo", "print arguments", |args| kprintln!("{args}"));

command!("uptime", "time since boot", |_| {
    let t = timer::ticks();
    kprintln!("up {} s ({} ticks at {} Hz)", t / timer::TICK_HZ as u32, t, timer::TICK_HZ);
});

/// Registered by whoever owns a cross-core transport: replaces `ps`
/// output with the every-core view (the bench registers the old
/// `psall` body here). Unset = local table only.
static PS_ALL: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

pub fn set_ps_all(f: fn()) {
    PS_ALL.store(f as usize, core::sync::atomic::Ordering::Release);
}

command!("ps", "thread table (all reachable cores)", |_| {
    match PS_ALL.load(core::sync::atomic::Ordering::Acquire) {
        0 => {}
        raw => {
            // SAFETY: stored from a valid fn in `set_ps_all`.
            let f: fn() = unsafe { core::mem::transmute(raw) };
            return f();
        }
    }
    let smp = sched::core_count() > 1;
    kprintln!("  id name                 state     prio{}", if smp { "  core" } else { "" });
    sched::threads(|id, name, state, prio, base| {
        let core = match (smp, sched::thread_core(id)) {
            (false, _) => cell(format_args!("")),
            (true, Some(c)) => cell(format_args!("  c{c}")),
            (true, None) => cell(format_args!("  -")),
        };
        if prio == base {
            kprintln!("  {:>2} {name:<20} {state:<9} {prio}{}", id.index(), core.as_str());
        } else {
            kprintln!(
                "  {:>2} {name:<20} {state:<9} {prio} (base {base}){}",
                id.index(),
                core.as_str()
            );
        }
    });
});

command!("stacks", "stack high-water marks per thread", |_| {
    kprintln!("  id name                 stack used/total");
    sched::threads(|id, name, _s, _p, _b| match sched::stack_usage(id) {
        Some((used, total)) => kprintln!("  {:>2} {name:<20} {used:>5}/{total} bytes", id.index()),
        None => kprintln!("  {:>2} {name:<20}     -/- (boot stack)", id.index()),
    });
});

/// A table cell rendered into a stack buffer, so a column can be padded
/// to a fixed width whether it holds a number or a dash. Avoids a
/// combinatorial pile of format branches per row.
struct Cell {
    buf: [u8; 24],
    len: usize,
}

impl Cell {
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

impl core::fmt::Write for Cell {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

fn cell(args: core::fmt::Arguments) -> Cell {
    let mut c = Cell { buf: [0; 24], len: 0 };
    let _ = core::fmt::Write::write_fmt(&mut c, args);
    c
}

command!("lscore", "cores of this SoC, arch and clock", |_| {
    let p = crate::platform();
    if p.cpus.is_empty() {
        kprintln!("lscore: this board has not declared its cores");
        return;
    }
    // Measured against a clock source independent of the core, so a
    // stale constant or an unexpected bootloader setup shows up here
    // rather than being quietly repeated back to us.
    let measured_khz = (p.measure_cpu_hz)() / 1000;
    kprintln!("  core    arch         MHz  measured  cluster  state");
    for c in p.cpus {
        // Only the core running this kernel can be measured, or reported
        // as running; an AMP peer may not even be powered.
        let this = c.id == p.core_id;
        let nominal = if c.mhz == 0 {
            cell(format_args!("-"))
        } else {
            cell(format_args!("{}", c.mhz))
        };
        // A peer's state is reported from evidence, not the table: probe
        // it (the hook actively queries over IPC) rather than printing a
        // shrug for a core that may be answering queries right now. An
        // answering peer measures its own clock and reports it, so the
        // measured column fills for every core that can be asked.
        let probe = if this { None } else { peer_probe(c.id) };
        let state = if this {
            "running ThyraOS"
        } else {
            match probe {
                Some(PeerState::Answering { .. }) => "online (answered probe)",
                Some(PeerState::Silent) => "no answer to probe",
                None => "-",
            }
        };
        let mkhz = if this {
            measured_khz
        } else {
            match probe {
                Some(PeerState::Answering { measured_hz }) => measured_hz / 1000,
                _ => 0,
            }
        };
        let measured = if mkhz > 0 {
            cell(format_args!("{}.{:02}", mkhz / 1000, (mkhz % 1000) / 10))
        } else {
            cell(format_args!("-"))
        };
        let cluster = match c.cluster {
            Some(cl) => cell(format_args!("{cl}")),
            None => cell(format_args!("-")),
        };
        kprintln!(
            "  {:<7} {:<11} {:>4}  {:>8}  {:>7}  {}",
            c.name,
            c.arch,
            nominal.as_str(),
            measured.as_str(),
            cluster.as_str(),
            state
        );
    }
    if measured_khz == 0 {
        kprintln!("  (no clock reference independent of the core here: MHz is declared, not measured)");
    }
});

command!("lsmem", "memory map: kind, size and speed", |_| {
    let p = crate::platform();
    if p.memories.is_empty() {
        kprintln!("lsmem: this board has not declared its memories");
    } else {
        kprintln!("  {:<12} {:<6}  {:<10}  {:>7}     {}", "name", "kind", "base", "size", "speed");
        let mut total = 0usize;
        for m in p.memories {
            total += m.len;
            kprintln!(
                "  {:<12} {:<6}  {:#010x}  {:>7} kB  {}",
                m.name,
                m.kind.as_str(),
                m.base,
                m.len / 1024,
                if m.speed.is_empty() { "-" } else { m.speed }
            );
        }
        kprintln!("  total {} kB across {} regions", total / 1024, p.memories.len());
    }
});

command!("reboot", "reset the SoC", |_| {
    kprintln!("rebooting…");
    (crate::platform().reboot)()
});

/// Peer kill, registered alongside [`set_ps_all`] by the transport
/// owner: `fn(core, thread) -> answered`.
static PEER_KILL: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

pub fn set_peer_kill(f: fn(u8, u32) -> bool) {
    PEER_KILL.store(f as usize, core::sync::atomic::Ordering::Release);
}

command!("kill", "kill [cN] <id>: terminate a thread (ids from ps)", |args| {
    let mut w = args.split_whitespace();
    match (w.next(), w.next()) {
        (Some(core), Some(id)) if core.starts_with('c') => {
            let (Ok(core), Ok(id)) = (core[1..].parse::<u8>(), id.parse::<u32>()) else {
                return kprintln!("usage: kill [cN] <id>");
            };
            if core as usize == crate::task::current_core().0 as usize {
                return kprintln!("that is this core; plain `kill {id}`");
            }
            match PEER_KILL.load(core::sync::atomic::Ordering::Acquire) {
                0 => kprintln!("no transport to core {core} in this image"),
                raw => {
                    // SAFETY: stored from a valid fn in `set_peer_kill`.
                    let f: fn(u8, u32) -> bool = unsafe { core::mem::transmute(raw) };
                    if f(core, id) {
                        kprintln!("thread {id} killed on c{core}");
                    } else {
                        kprintln!("c{core} refused or did not answer");
                    }
                }
            }
        }
        (Some(id), None) => match id.parse::<usize>() {
            Err(_) => kprintln!("usage: kill [cN] <id>"),
            Ok(id) => match sched::kill(sched::ThreadId::from_index(id)) {
                Ok(()) => kprintln!("thread {id} killed"),
                Err(e) => kprintln!("kill {id}: {e}"),
            },
        },
        _ => kprintln!("usage: kill [cN] <id>"),
    }
});

command!("heartbeat", "heartbeat on|off", |args| match args {
    "on" => timer::set_heartbeat(true),
    "off" => timer::set_heartbeat(false),
    _ => kprintln!("usage: heartbeat on|off"),
});

/// Set by the `exit` builtin, consumed by [`session`] right after the
/// command returns. Per image, and there is one session per image.
static EXIT_REQUESTED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

command!("exit", "close this shell session", |_| {
    EXIT_REQUESTED.store(true, core::sync::atomic::Ordering::Release);
});

fn take_exit_request() -> bool {
    EXIT_REQUESTED.swap(false, core::sync::atomic::Ordering::AcqRel)
}

// ---- the shell task --------------------------------------------------------

/// Tried when no registered command matches the line; returns true
/// when it handled it. The path tree installs one that executes apps
/// straight from a mounted volume, so programs on disk ARE commands.
pub type CommandFallback = fn(line: &str) -> bool;

static FALLBACK: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

pub fn set_command_fallback(f: CommandFallback) {
    FALLBACK.store(f as usize, core::sync::atomic::Ordering::Release);
}

fn execute(line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    for c in registry() {
        if c.name == word {
            return (c.run)(rest.trim());
        }
    }
    match FALLBACK.load(core::sync::atomic::Ordering::Acquire) {
        0 => {}
        raw => {
            // SAFETY: stored from a valid fn in `set_command_fallback`.
            let f = unsafe { core::mem::transmute::<usize, CommandFallback>(raw) };
            if f(line) {
                return;
            }
        }
    }
    kprintln!("unknown command '{word}' (try: help)");
}

/// How many previous command lines the shell remembers.
pub const HISTORY: usize = 5;
const LINE_MAX: usize = 128;

// ---- tab completion --------------------------------------------------------

/// What probing a peer core learned (see [`set_peer_probe`]): it
/// answered a live query just now (possibly reporting its own measured
/// clock in Hz; 0 when it could not measure), or it did not.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PeerState {
    Answering { measured_hz: u32 },
    Silent,
}

/// A peer-liveness probe: actively ask the given core whether it is
/// alive (however the platform's IPC does that); `None` when this
/// image has no way to ask. Installed by whoever owns the cross-core
/// channels, so `lscore` reports evidence instead of shrugging.
pub type PeerProbe = fn(core_id: u8) -> Option<PeerState>;

static PEER_PROBE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

pub fn set_peer_probe(f: PeerProbe) {
    PEER_PROBE.store(f as usize, core::sync::atomic::Ordering::Release);
}

fn peer_probe(core_id: u8) -> Option<PeerState> {
    match PEER_PROBE.load(core::sync::atomic::Ordering::Acquire) {
        0 => None,
        raw => {
            // SAFETY: stored from a valid `PeerProbe` in `set_peer_probe`.
            let f = unsafe { core::mem::transmute::<usize, PeerProbe>(raw) };
            f(core_id)
        }
    }
}

/// A completion source: called with the whole line and the word being
/// completed (the text after the last space); calls `emit` once per
/// candidate, each a full replacement for that word. Candidates ending
/// in '/' are treated as "more to come" (no space appended).
pub type Completer = fn(line: &str, word: &str, emit: &mut dyn FnMut(&str));

static COMPLETER: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Install the argument completer (command names complete natively).
/// One per image; last write wins.
pub fn set_completer(f: Completer) {
    COMPLETER.store(f as usize, core::sync::atomic::Ordering::Release);
}

fn completer() -> Option<Completer> {
    match COMPLETER.load(core::sync::atomic::Ordering::Acquire) {
        0 => None,
        // SAFETY: stored from a valid `Completer` in `set_completer`.
        raw => Some(unsafe { core::mem::transmute::<usize, Completer>(raw) }),
    }
}

/// Enumerate candidates for the word starting at `word_start`: command
/// names when it is the first word, else whatever the installed
/// completer offers.
fn candidates(line: &str, word_start: usize, f: &mut dyn FnMut(&str)) {
    let word = &line[word_start..];
    if word_start == 0 {
        for c in registry() {
            if c.name.starts_with(word) {
                f(c.name);
            }
        }
    } else if let Some(comp) = completer() {
        comp(line, word, f);
    }
}

enum Esc {
    /// A bare ESC press (no sequence followed).
    Bare,
    /// A CSI sequence `ESC [ x`, carrying its final byte.
    Csi(u8),
    /// ESC followed by an ordinary byte, which is handed back.
    Then(u8),
}

/// Distinguish a bare ESC from an arrow key: terminals send the whole
/// `ESC [ A` burst at once, so a brief non-blocking poll settles it.
fn read_escape(try_read: fn() -> Option<u8>) -> Esc {
    for _ in 0..20 {
        if let Some(b) = try_read() {
            if b != b'[' {
                return Esc::Then(b);
            }
            for _ in 0..20 {
                if let Some(f) = try_read() {
                    return Esc::Csi(f);
                }
                sched::sleep(1);
            }
            return Esc::Bare;
        }
        sched::sleep(1);
    }
    Esc::Bare
}

/// Idle gap after which the next keystroke on an empty line is treated
/// as a fresh attachment and greeted with [`greeting`]. A raw UART has
/// no connect event, so activity-after-silence is the only signal;
/// transports that DO have one (a future telnet accept) should call
/// [`greeting`] directly instead.
pub const GREET_AFTER_IDLE_S: u32 = 60;

/// The attachment banner: who this is, what it runs on, and the
/// one-line core and memory summary (details: `lscore`, `lsmem`).
pub fn greeting() {
    let p = crate::platform();
    kprintln!("");
    if p.platform.is_empty() {
        kprintln!("{} v{}", crate::NAME, crate::VERSION);
    } else {
        kprintln!("{} v{} on {} ({})", crate::NAME, crate::VERSION, p.platform, p.arch);
    }
    if !p.cpus.is_empty() {
        kprint!("cores:");
        for (i, c) in p.cpus.iter().enumerate() {
            kprint!("{} {}", if i > 0 { "," } else { "" }, c.name);
            if c.mhz > 0 {
                kprint!(" @ {} MHz", c.mhz);
            }
        }
        kprintln!("");
    }
    if !p.memories.is_empty() {
        let total: usize = p.memories.iter().map(|m| m.len).sum();
        kprintln!(
            "memory: {} kB in {} region{}",
            total / 1024,
            p.memories.len(),
            if p.memories.len() == 1 { "" } else { "s" }
        );
    }
    kprintln!("type 'help' for commands, 'lscore'/'lsmem' for detail");
}

/// One shell session: runs until the `exit` builtin. `read` supplies
/// keystrokes (blocking) and `try_read` the same source without
/// blocking (used to decode escape sequences). Output goes to the
/// console, which on a remote AMP core means the log ring, so a
/// peer-driven shell needs nothing more than a byte channel for its
/// input (see the shell example's `connect`, whose remote side loops
/// on this and signals the tunnel when a session closes).
///
/// Line editing: backspace, ESC clears the line, up/down walk the last
/// [`HISTORY`] commands. A keystroke on an empty line after
/// [`GREET_AFTER_IDLE_S`] of silence prints [`greeting`] first, so
/// attaching a terminal and pressing Enter identifies the system.
pub fn session(prompt: &str, read: fn() -> u8, try_read: fn() -> Option<u8>) {
    let mut line = [0u8; LINE_MAX];
    let mut len = 0usize;
    // history[0] is the most recent; `browse` is None when editing a
    // fresh line, Some(i) while walking older entries.
    let mut history = [[0u8; LINE_MAX]; HISTORY];
    let mut hist_len = [0usize; HISTORY];
    let mut stored = 0usize;
    let mut browse: Option<usize> = None;

    let redraw = |line: &[u8], len: usize| {
        // CR + erase-to-end-of-line, then reprint prompt and buffer.
        kprint!("\r\x1b[K{prompt}");
        for &b in &line[..len] {
            kprint!("{}", b as char);
        }
    };

    kprint!("{prompt}");
    let mut last_activity = timer::ticks();
    loop {
        let b = read();
        let now = timer::ticks();
        let idle = now.wrapping_sub(last_activity);
        last_activity = now;
        if len == 0 && idle > GREET_AFTER_IDLE_S.saturating_mul(timer::TICK_HZ as u32) {
            greeting();
            kprint!("{prompt}");
        }
        match b {
            b'\r' | b'\n' => {
                kprintln!("");
                let text = core::str::from_utf8(&line[..len]).unwrap_or("");
                if !text.trim().is_empty() {
                    // Push onto the front, dropping the oldest.
                    for i in (1..HISTORY).rev() {
                        history[i] = history[i - 1];
                        hist_len[i] = hist_len[i - 1];
                    }
                    history[0][..len].copy_from_slice(&line[..len]);
                    hist_len[0] = len;
                    stored = (stored + 1).min(HISTORY);
                }
                execute(text);
                if take_exit_request() {
                    kprintln!("bye.");
                    return;
                }
                len = 0;
                browse = None;
                kprint!("{prompt}");
            }
            0x08 | 0x7f => {
                if len > 0 {
                    len -= 1;
                    kprint!("\x08 \x08");
                }
            }
            0x1b => match read_escape(try_read) {
                Esc::Bare => {
                    len = 0;
                    browse = None;
                    redraw(&line, len);
                }
                Esc::Csi(b'A') => {
                    // Older: None -> 0 -> 1 ... up to what we have.
                    let next = match browse {
                        None if stored > 0 => Some(0),
                        Some(i) if i + 1 < stored => Some(i + 1),
                        other => other,
                    };
                    if let Some(i) = next {
                        browse = Some(i);
                        len = hist_len[i];
                        line[..len].copy_from_slice(&history[i][..len]);
                        redraw(&line, len);
                    }
                }
                Esc::Csi(b'B') => {
                    // Newer; stepping past the newest clears the line.
                    match browse {
                        Some(0) | None => {
                            browse = None;
                            len = 0;
                        }
                        Some(i) => {
                            browse = Some(i - 1);
                            len = hist_len[i - 1];
                            line[..len].copy_from_slice(&history[i - 1][..len]);
                        }
                    }
                    redraw(&line, len);
                }
                Esc::Csi(_) => {}
                Esc::Then(b) if (0x20..=0x7e).contains(&b) => {
                    // ESC then a printable: treat the ESC as "clear line".
                    len = 1;
                    line[0] = b;
                    browse = None;
                    redraw(&line, len);
                }
                Esc::Then(_) => {}
            },
            0x09 => {
                // Tab. Work on a copy so the enumeration can borrow it
                // while we edit the real buffer.
                let snapshot = line;
                let Ok(text) = core::str::from_utf8(&snapshot[..len]) else { continue };
                let word_start = text.rfind(' ').map(|i| i + 1).unwrap_or(0);
                let word_len = len - word_start;

                // Pass 1: count and fold the longest common prefix.
                let mut n = 0usize;
                let mut lcp = [0u8; LINE_MAX];
                let mut lcp_len = 0usize;
                candidates(text, word_start, &mut |cand| {
                    let cb = cand.as_bytes();
                    if n == 0 {
                        lcp_len = cb.len().min(LINE_MAX - word_start);
                        lcp[..lcp_len].copy_from_slice(&cb[..lcp_len]);
                    } else {
                        let mut k = 0;
                        while k < lcp_len && k < cb.len() && lcp[k] == cb[k] {
                            k += 1;
                        }
                        lcp_len = k;
                    }
                    n += 1;
                });
                if n == 0 {
                    continue;
                }
                if lcp_len > word_len {
                    line[word_start..word_start + lcp_len].copy_from_slice(&lcp[..lcp_len]);
                    len = word_start + lcp_len;
                }
                if n == 1 {
                    // Unique: close the word, unless it opens a directory.
                    if lcp_len > 0 && lcp[lcp_len - 1] != b'/' && len < LINE_MAX {
                        line[len] = b' ';
                        len += 1;
                    }
                    redraw(&line, len);
                } else if lcp_len > word_len {
                    redraw(&line, len); // partial progress
                } else {
                    // Stuck on an ambiguity: show the choices.
                    kprintln!("");
                    candidates(text, word_start, &mut |cand| {
                        kprintln!("  {cand}");
                    });
                    redraw(&line, len);
                }
            }
            0x20..=0x7e => {
                if len < line.len() {
                    line[len] = b;
                    len += 1;
                    kprint!("{}", b as char);
                }
            }
            _ => {}
        }
    }
}

/// Run sessions forever: `exit` closes one, the next keystroke opens a
/// fresh one (greeted, like any new attachment). The console transport
/// has no connection to tear down, so this is what "closing" means
/// there; transports with a real link (the remote shell's tunnel, a
/// future TCP server) loop on [`session`] themselves and close the
/// link between sessions.
pub fn serve(prompt: &str, read: fn() -> u8, try_read: fn() -> Option<u8>) -> ! {
    loop {
        session(prompt, read, try_read);
        kprintln!("(session closed; press any key to open a new one)");
        let _ = read();
        greeting();
    }
}

fn shell_main(_: usize) {
    // Small grace so AMP peers' boot lines land above the first prompt.
    sched::sleep_ms(300);
    kprintln!("ThyraOS shell, type 'help'");
    serve("thyra> ", console::stdin_read, console::stdin_try_read);
}

// Self-register the shell task on the console-owning core.
static SHELL_TASK: Task<8192> = Task::new();

fn spawn_hook(core: CoreId, cluster: ClusterId) {
    if Placement::core(0).matches(core, cluster) {
        SHELL_TASK
            .spawn_arg("shell", 2, shell_main, 0)
            .expect("spawn shell");
    }
}

#[link_section = ".thyra_tasks"]
#[used]
static REGISTRATION: fn(CoreId, ClusterId) = spawn_hook;
