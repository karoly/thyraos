#![no_std]

//! The interactive console shell: line editor, history, tab
//! completion, the read-execute loop, and the builtins.
//!
//! Link this crate into an image to get a shell; the platform userland
//! already does. Commands self-register from any linked crate via
//! [`thyra_cmd::command!`]:
//!
//! ```ignore
//! thyra_cmd::command!("temp", "die temperature", |_args| {
//!     kprintln!("...");
//! });
//! ```
//!
//! Builtins: help, uptime, ps, stacks, lscore, lsmem, kill, heartbeat,
//! reboot and exit. `echo` was one and is now a program: see
//! `apps/echo`, and ADR 0001 for why that direction. A command exists exactly when its crate
//! is linked, so the registry is the authority on those; a word can
//! also name a program on the search path, which the registry cannot
//! see. `help` asks both, and so does completing a first word.

use thyra_cmd::{command, registry};
use thyra_kernel::hook::AtomicHook;
use thyra_kernel::task::{ClusterId, CoreId, Placement, Task};
use thyra_kernel::{console, kprint, kprintln, sched, timer};

// The Command type and the command! macro live in `thyra-cmd`, a
// zero-dependency leaf; this crate is the interactive session on top
// of that registry.

// ---- builtins --------------------------------------------------------------

/// A program's name and where it came from, copied so the listing can
/// be sorted before it is printed: the names arrive from a volume
/// iteration and do not outlive it.
#[derive(Clone, Copy)]
struct Prog {
    name: [u8; 20],
    name_len: usize,
    from: [u8; 10],
    from_len: usize,
}

impl Prog {
    const fn new() -> Self {
        Prog { name: [0; 20], name_len: 0, from: [0; 10], from_len: 0 }
    }

    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }

    fn from(&self) -> &str {
        core::str::from_utf8(&self.from[..self.from_len]).unwrap_or("?")
    }
}

fn fill(dst: &mut [u8], len: &mut usize, src: &str) {
    *len = src.len().min(dst.len());
    dst[..*len].copy_from_slice(&src.as_bytes()[..*len]);
}

command!("help", "list commands and programs", |_| {
    // Alphabetical, because this is a list people read to find a name
    // they half remember. The registry's own order is the linker's,
    // which is to say the order crates happened to be linked in, and
    // that is not an order anyone can search by eye.
    const MAX: usize = 96;
    let reg = registry();
    kprintln!("commands:");
    let mut sorted: [Option<&'static thyra_cmd::Command>; MAX] = [None; MAX];
    let n = reg.len().min(MAX);
    for (slot, c) in sorted.iter_mut().zip(reg.iter()) {
        *slot = Some(c);
    }
    sorted[..n].sort_unstable_by_key(|c| c.map(|c| c.name).unwrap_or(""));
    for c in sorted[..n].iter().flatten() {
        kprintln!("  {:<10} {}", c.name, c.help);
    }
    // A registry larger than the buffer is a diagnostic, not a reason
    // to print nothing: the rest follow in the order they were linked.
    for c in reg.iter().skip(MAX) {
        kprintln!("  {:<10} {}", c.name, c.help);
    }

    // Programs are the other half of what a word can mean, and a
    // listing that shows only half of it is worse than no listing:
    // it reads as "that is everything" when it is not.
    if let Some(list) = PROGRAMS.get() {
        const PROGS: usize = 32;
        let mut progs = [Prog::new(); PROGS];
        let mut count = 0usize;
        list(&mut |name, from| {
            if count < PROGS {
                let p = &mut progs[count];
                fill(&mut p.name, &mut p.name_len, name);
                fill(&mut p.from, &mut p.from_len, from);
                count += 1;
            }
        });
        if count > 0 {
            progs[..count].sort_unstable_by(|a, b| a.name().cmp(b.name()));
            kprintln!("programs:");
            for p in &progs[..count] {
                kprintln!("  {:<10} {}", p.name(), p.from());
            }
        }
    }
});

// Both of these are programs in `/bin` on an image with a root, and
// linked here on an image without one. See the `programs` feature: an
// image that cannot hold a file cannot be given the program back, so
// deleting them outright would take `echo` off a board for good.
#[cfg(not(feature = "programs"))]
command!("echo", "print arguments", |args| kprintln!("{args}"));

#[cfg(not(feature = "programs"))]
command!("uptime", "time since boot", |_| {
    let t = timer::ticks();
    kprintln!("up {} s ({} ticks at {} Hz)", t / timer::TICK_HZ as u32, t, timer::TICK_HZ);
});

/// Why the program search path could not have supplied a word, when
/// the reason is the path rather than the word: no root mounted, or no
/// `/bin` on it. Unset, or `None`, means the path is fine and the word
/// simply is not a command.
static PATH_STATUS: AtomicHook<fn() -> Option<&'static str>> = AtomicHook::new();

pub fn set_path_status(f: fn() -> Option<&'static str>) {
    PATH_STATUS.set(f);
}

/// Registered by whoever owns a cross-core transport: replaces `ps`
/// output with the every-core view (the bench registers the old
/// `psall` body here). Unset = local table only.
static PS_ALL: AtomicHook<fn()> = AtomicHook::new();

pub fn set_ps_all(f: fn()) {
    PS_ALL.set(f);
}

#[cfg(not(feature = "programs"))]
command!("ps", "thread table (all reachable cores)", |_| {
    if let Some(f) = PS_ALL.get() {
        return f();
    }
    let single = sched::core_count() == 1;
    ps_header();
    sched::threads(|id, name, state, prio, base| {
        // On one core every thread belongs to it, running or not. On
        // several, only a running thread is anywhere in particular.
        let core = sched::thread_core(id).or(single.then_some(0));
        // The stack figure is a high-water mark: how deep it has EVER
        // been, not how deep it is now.
        ps_row(core, id.index(), name, state, prio, base, sched::stack_usage(id));
    });
});

/// A table's column names, in inverse video so the row reads as a
/// header and never as an entry: `ps`, `ls`, `lscore`, `lsmem` and
/// `df` all print theirs through this.
pub fn table_header(args: core::fmt::Arguments) {
    kprintln!("\x1b[7m{args}\x1b[0m");
}

#[cfg(not(feature = "programs"))]
command!("stacks", "stack high-water marks per thread", |_| {
    table_header(format_args!("  {:>2} {:<20} {}", "id", "name", "stack used/total"));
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

// ---- the thread table ------------------------------------------------------
// The header and the row live together and share one format string, so
// a column cannot drift between them. `ps` prints a mixture of rows
// describing this kernel's threads and a peer kernel's, and until the
// two shared a renderer they did not agree on which column came first,
// let alone on its width.

/// What the core column says: the core a thread is running on, or that
/// it is running on none. A thread that is merely ready belongs to no
/// core, and saying so is more use than naming the one it last used.
pub fn ps_header() {
    table_header(format_args!(
        "  {:>4}  {:>2}  {:<20} {:<9} {:>4}  {:<10}",
        "core", "id", "name", "state", "prio", "stack"
    ));
}

/// One row of the thread table.
///
/// The base priority is printed only when it differs from the current
/// one, and after the last column rather than inside it. A thread whose
/// priority has been raised by an inheritance is the exception worth
/// pointing at; printing "(base 255)" against every ordinary thread
/// costs a column of alignment to say nothing.
pub fn ps_row(
    core: Option<usize>,
    id: usize,
    name: &str,
    state: impl core::fmt::Display,
    prio: u8,
    base: u8,
    stack: Option<(usize, usize)>,
) {
    let core = match core {
        Some(c) => cell(format_args!("c{c}")),
        None => cell(format_args!("-")),
    };
    let stack = match stack {
        Some((used, total)) => cell(format_args!("{used}/{total}")),
        None => cell(format_args!("-")),
    };
    if prio == base {
        kprintln!(
            "  {:>4}  {:>2}  {name:<20} {state:<9} {prio:>4}  {}",
            core.as_str(),
            id,
            stack.as_str(),
        );
    } else {
        kprintln!(
            "  {:>4}  {:>2}  {name:<20} {state:<9} {prio:>4}  {:<12}  (base {base})",
            core.as_str(),
            id,
            stack.as_str(),
        );
    }
}

/// Measuring a core's clock means running on it.
///
/// A pinned probe is the only honest way to fill the column for a
/// sibling core, and whether it gets picked up at all is the same
/// evidence the AMP peer probe reports: a core that never runs the
/// thread is a core that is not running threads.
static CLOCK_PROBE: Task<4096> = Task::new();
static PROBE_HZ: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

fn clock_probe() {
    let hz = (thyra_kernel::platform().measure_cpu_hz)();
    // Zero is the "has not answered" value, so a core whose measurement
    // genuinely comes back zero must not read as silent.
    PROBE_HZ.store(hz.max(1), core::sync::atomic::Ordering::Release);
}

/// Measure `core`'s clock on `core`. `None` if it never ran the probe.
fn measure_on(core: usize) -> Option<u32> {
    use core::sync::atomic::Ordering;
    PROBE_HZ.store(0, Ordering::Release);
    let id = CLOCK_PROBE.spawn_on("clockprobe", 2, 1 << core, clock_probe).ok()?;
    // Bounded, because the whole point is to report on a core that may
    // not be running anything: waiting for it would hang the shell on
    // exactly the board this is meant to diagnose. The measurement
    // itself is a 20 ms window.
    for _ in 0..40 {
        if PROBE_HZ.load(Ordering::Acquire) != 0 {
            break;
        }
        sched::sleep_ms(5);
    }
    let hz = PROBE_HZ.load(Ordering::Acquire);
    if hz == 0 {
        // Still sitting Ready on a core that is not scheduling. Leave
        // the slot taken rather than free one a thread still owns; the
        // next `lscore` reports it silent again, which is the truth.
        return None;
    }
    sched::join(id);
    CLOCK_PROBE.release();
    Some(hz)
}

command!("lscore", "cores of this SoC, arch and clock", |_| {
    let p = thyra_kernel::platform();
    if p.cpus.is_empty() {
        kprintln!("lscore: this board has not declared its cores");
        return;
    }
    // Measured against a clock source independent of the core, so a
    // stale constant or an unexpected bootloader setup shows up here
    // rather than being quietly repeated back to us.
    //
    // On an SMP image the measurement has to be pinned. It counts
    // cycles on the core it starts on and reads the counter again at
    // the end of the window, so a thread that migrates in between
    // subtracts one core's cycle counter from another's. Unpinned on
    // this board it reported 1924.56 MHz for a core running at 792.
    let smp = sched::core_count() > 1;
    let measured_khz = if smp {
        measure_on(p.core_id as usize).unwrap_or(0) / 1000
    } else {
        (p.measure_cpu_hz)() / 1000
    };
    table_header(format_args!("  {:<7} {:<11} {:>4}  {:>8}  {:>7}  {:<24}", "core", "arch", "MHz", "measured", "cluster", "state"));
    for c in p.cpus {
        // Three kinds of core, and they are answered differently. This
        // one, measured directly. A sibling this kernel schedules on,
        // measured by a thread pinned to it. An AMP peer, which runs a
        // kernel of its own and may not even be powered, asked over IPC.
        let this = c.id == p.core_id;
        let sibling = !this && smp && c.cluster.is_some() && (c.id as usize) < sched::core_count();
        let sibling_khz = if sibling { measure_on(c.id as usize).map(|hz| hz / 1000) } else { None };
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
        let probe = if this || sibling { None } else { peer_probe(c.id) };
        let state = if this {
            "running ThyraOS"
        } else if sibling {
            match sibling_khz {
                Some(_) => "scheduling for this kernel",
                None => "in this image, not scheduling",
            }
        } else {
            match probe {
                Some(PeerState::Answering { .. }) => "online (answered probe)",
                Some(PeerState::Silent) => "no answer to probe",
                None => "-",
            }
        };
        let mkhz = if this {
            measured_khz
        } else if sibling {
            sibling_khz.unwrap_or(0)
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

command!("machine", "this board's identity and the MAC it gives", |_| {
    let p = thyra_kernel::platform();
    kprintln!("  board   {}", p.platform);
    let mut buf = [0u8; 16];
    let (n, source) = thyra_kernel::machine::id(&mut buf);
    kprint!("  id      ");
    for b in &buf[..n] {
        kprint!("{b:02x}");
    }
    kprintln!("");
    kprintln!("  source  {}", source.as_str());
    let (m, _) = thyra_kernel::machine::mac_address();
    kprintln!(
        "  mac     {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0], m[1], m[2], m[3], m[4], m[5]
    );
    if !source.unique() {
        kprintln!("  two of these on one segment would answer to the same address");
    }
});

command!("lsmem", "memory map: kind, size and speed", |_| {
    let p = thyra_kernel::platform();
    if p.memories.is_empty() {
        kprintln!("lsmem: this board has not declared its memories");
    } else {
        table_header(format_args!("  {:<12} {:<6}  {:<10}  {:>7}     {:<10}", "name", "kind", "base", "size", "speed"));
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
    // Who has taken what inside those regions: the image's own RAM,
    // a driver's buffers, a block that owns a span while it runs.
    // Nothing may claim a span that overlaps one of these.
    let mut any = false;
    thyra_kernel::mem::for_each(|c| {
        if !any {
            kprintln!("");
            table_header(format_args!(
                "  {:<10}  {:<10}  {:>7}     {:<12} {:<10}",
                "claimed", "end", "size", "holder", "thread"
            ));
            any = true;
        }
        // A claim with no thread belongs to the system for as long as
        // it runs, and has no thread to name.
        match c.thread {
            Some(t) => kprintln!(
                "  {:#010x}  {:#010x}  {:>7} kB  {:<12} {}",
                c.base, c.end(), c.len / 1024, c.owner, t.index()
            ),
            None => kprintln!(
                "  {:#010x}  {:#010x}  {:>7} kB  {:<12} {}",
                c.base, c.end(), c.len / 1024, c.owner, "-"
            ),
        }
    });
});

command!("reboot", "reset the SoC", |_| {
    kprintln!("rebooting…");
    (thyra_kernel::platform().reboot)()
});

#[cfg(not(feature = "programs"))]
command!("kill", "kill [cN] <id>: terminate a thread (ids from ps)", |args| {
    let mut w = args.split_whitespace();
    match (w.next(), w.next()) {
        (Some(core), Some(id)) if core.starts_with('c') => {
            let (Ok(core), Ok(id)) = (core[1..].parse::<u8>(), id.parse::<u32>()) else {
                return kprintln!("usage: kill [cN] <id>");
            };
            if core as usize == thyra_kernel::task::current_core().0 as usize {
                return kprintln!("that is this core; plain `kill {id}`");
            }
            // The same hook an app's `kill` reaches through the ABI:
            // the transport owner registers it with the kernel, and
            // there is one path to a peer's thread rather than two.
            if !thyra_kernel::api::peer_kill_possible() {
                kprintln!("no transport to core {core} in this image");
            } else if thyra_kernel::api::peer_kill(core, id) {
                kprintln!("thread {id} killed on c{core}");
            } else {
                kprintln!("c{core} refused or did not answer");
            }
        }
        (Some(id), None) => match id.parse::<usize>() {
            Err(_) => kprintln!("usage: kill [cN] <id>"),
            // Bounds-check the operator's number HERE: from_index
            // clamps, and a clamped typo (kill 99) would silently
            // target the highest live slot instead.
            Ok(id) if id >= sched::MAX_THREADS => kprintln!("kill {id}: no such thread"),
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

static FALLBACK: AtomicHook<CommandFallback> = AtomicHook::new();

pub fn set_command_fallback(f: CommandFallback) {
    FALLBACK.set(f);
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
    if let Some(f) = FALLBACK.get() {
        if f(line) {
            return;
        }
    }
    // A word is unknown for two different reasons, and the difference
    // matters on a board that was just flashed: either there is no such
    // command, or the search path itself is not working yet, in which
    // case the commands that became programs are all missing at once.
    // Whoever owns the path says which, since the shell cannot know.
    match PATH_STATUS.get().and_then(|f| f()) {
        Some(why) => kprintln!("unknown command '{word}' ({why})"),
        None => kprintln!("unknown command '{word}' (try: help)"),
    }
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

static PEER_PROBE: AtomicHook<PeerProbe> = AtomicHook::new();

pub fn set_peer_probe(f: PeerProbe) {
    PEER_PROBE.set(f);
}

fn peer_probe(core_id: u8) -> Option<PeerState> {
    PEER_PROBE.get().and_then(|f| f(core_id))
}

/// A completion source: called with the whole line and the word being
/// completed (the text after the last space); calls `emit` once per
/// candidate, each a full replacement for that word. Candidates ending
/// in '/' are treated as "more to come" (no space appended).
pub type Completer = fn(line: &str, word: &str, emit: &mut dyn FnMut(&str));

static COMPLETER: AtomicHook<Completer> = AtomicHook::new();

/// Install the argument completer (command names complete natively).
/// One per image; last write wins.
pub fn set_completer(f: Completer) {
    COMPLETER.set(f);
}

fn completer() -> Option<Completer> {
    COMPLETER.get()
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
        // Programs complete like commands, because they are typed
        // like commands. Without this a command that moved to `/bin`
        // would still run and simply stop being discoverable, which
        // is the worse half of both worlds.
        if let Some(list) = PROGRAMS.get() {
            list(&mut |name, _| {
                if name.starts_with(word) {
                    f(name);
                }
            });
        }
        // A first word with a '/' is a program path (the exec
        // fallback runs those), so paths complete there too.
        if word.contains('/') {
            if let Some(comp) = completer() {
                comp(line, word, f);
            }
        }
    } else if let Some(comp) = completer() {
        comp(line, word, f);
    }
}

enum Esc {
    /// A bare ESC press (no sequence followed).
    Bare,
    /// A CSI sequence `ESC [ <param> x`: the final byte and its first
    /// numeric parameter (0 when none was sent). Arrows arrive as
    /// `ESC [ A`; editing keys as `ESC [ 3 ~` (Delete) and friends.
    Csi(u8, u32),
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
            // Collect `ESC [ <digits> (; more) <final>`; only the first
            // numeric parameter matters to a line editor.
            let mut param = 0u32;
            let mut first_done = false;
            for _ in 0..40 {
                if let Some(f) = try_read() {
                    match f {
                        b'0'..=b'9' if !first_done => {
                            param = param.saturating_mul(10) + (f - b'0') as u32;
                        }
                        b';' => first_done = true,
                        0x40..=0x7e => return Esc::Csi(f, param),
                        _ => {}
                    }
                } else {
                    sched::sleep(1);
                }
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
    let p = thyra_kernel::platform();
    kprintln!("");
    if p.platform.is_empty() {
        kprintln!("{} v{}", thyra_kernel::NAME, thyra_kernel::VERSION);
    } else {
        kprintln!("{} v{} on {} ({})", thyra_kernel::NAME, thyra_kernel::VERSION, p.platform, p.arch);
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
/// Line editing: insert and delete at a cursor the arrow keys (and
/// Home/End/Delete, Ctrl-A/Ctrl-E) move, backspace, ESC clears the
/// line, up/down walk the last [`HISTORY`] commands. A keystroke on an
/// empty line after [`GREET_AFTER_IDLE_S`] of silence prints
/// [`greeting`] first, so attaching a terminal and pressing Enter
/// identifies the system.
pub fn session(prompt: &str, read: fn() -> u8, try_read: fn() -> Option<u8>) {
    let mut line = [0u8; LINE_MAX];
    let mut len = 0usize;
    // Insertion point, 0..=len; every edit happens here.
    let mut cur = 0usize;
    // history[0] is the most recent; `browse` is None when editing a
    // fresh line, Some(i) while walking older entries.
    let mut history = [[0u8; LINE_MAX]; HISTORY];
    let mut hist_len = [0usize; HISTORY];
    let mut stored = 0usize;
    let mut browse: Option<usize> = None;

    let redraw = |line: &[u8], len: usize| {
        // CR + erase-to-end-of-line, then reprint prompt and buffer;
        // the terminal cursor ends at the line's end.
        kprint!("\r\x1b[K{prompt}");
        for &b in &line[..len] {
            kprint!("{}", b as char);
        }
    };
    // Cursor-left/right by n columns (no-ops at n = 0).
    let curs_left = |n: usize| {
        if n > 0 {
            kprint!("\x1b[{n}D");
        }
    };
    let curs_right = |n: usize| {
        if n > 0 {
            kprint!("\x1b[{n}C");
        }
    };
    // Repaint from the cursor to the end (after a mid-line edit), plus
    // one blank to cover a shrink, and park the terminal cursor back
    // at `cur`. `erase` is how many columns the line shrank by (0/1).
    let repaint_tail = |line: &[u8], len: usize, cur: usize, erase: usize| {
        for &b in &line[cur..len] {
            kprint!("{}", b as char);
        }
        for _ in 0..erase {
            kprint!(" ");
        }
        curs_left(len - cur + erase);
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
                cur = 0;
                browse = None;
                kprint!("{prompt}");
            }
            0x08 | 0x7f => {
                if cur > 0 {
                    line.copy_within(cur..len, cur - 1);
                    cur -= 1;
                    len -= 1;
                    kprint!("\x08");
                    repaint_tail(&line, len, cur, 1);
                }
            }
            0x01 => {
                // Ctrl-A: line start.
                curs_left(cur);
                cur = 0;
            }
            0x05 => {
                // Ctrl-E: line end.
                curs_right(len - cur);
                cur = len;
            }
            0x1b => match read_escape(try_read) {
                Esc::Bare => {
                    len = 0;
                    cur = 0;
                    browse = None;
                    redraw(&line, len);
                }
                Esc::Csi(b'A', _) => {
                    // Older: None -> 0 -> 1 ... up to what we have.
                    let next = match browse {
                        None if stored > 0 => Some(0),
                        Some(i) if i + 1 < stored => Some(i + 1),
                        other => other,
                    };
                    if let Some(i) = next {
                        browse = Some(i);
                        len = hist_len[i];
                        cur = len;
                        line[..len].copy_from_slice(&history[i][..len]);
                        redraw(&line, len);
                    }
                }
                Esc::Csi(b'B', _) => {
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
                    cur = len;
                    redraw(&line, len);
                }
                Esc::Csi(b'D', _) => {
                    if cur > 0 {
                        cur -= 1;
                        curs_left(1);
                    }
                }
                Esc::Csi(b'C', _) => {
                    if cur < len {
                        cur += 1;
                        curs_right(1);
                    }
                }
                // Home: CSI H, or CSI 1~/7~ in the tilde dialects.
                Esc::Csi(b'H', _) | Esc::Csi(b'~', 1) | Esc::Csi(b'~', 7) => {
                    curs_left(cur);
                    cur = 0;
                }
                // End: CSI F, or CSI 4~/8~.
                Esc::Csi(b'F', _) | Esc::Csi(b'~', 4) | Esc::Csi(b'~', 8) => {
                    curs_right(len - cur);
                    cur = len;
                }
                // Delete: CSI 3~, the character under the cursor.
                Esc::Csi(b'~', 3) => {
                    if cur < len {
                        line.copy_within(cur + 1..len, cur);
                        len -= 1;
                        repaint_tail(&line, len, cur, 1);
                    }
                }
                Esc::Csi(_, _) => {}
                Esc::Then(b) if (0x20..=0x7e).contains(&b) => {
                    // ESC then a printable: treat the ESC as "clear line".
                    len = 1;
                    cur = 1;
                    line[0] = b;
                    browse = None;
                    redraw(&line, len);
                }
                Esc::Then(_) => {}
            },
            0x09 => {
                // Tab completes the line's last word; a mid-line cursor
                // jumps to the end first so what is completed is what
                // the user sees.
                if cur < len {
                    curs_right(len - cur);
                    cur = len;
                }
                // Work on a copy so the enumeration can borrow it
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
                cur = len;
            }
            0x20..=0x7e => {
                if len < line.len() {
                    line.copy_within(cur..len, cur + 1);
                    line[cur] = b;
                    len += 1;
                    cur += 1;
                    kprint!("{}", b as char);
                    if cur < len {
                        repaint_tail(&line, len, cur, 0);
                    }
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

/// Work an image wants done before the first prompt, on this task's
/// stack.
///
/// It exists because of the stack, not the timing. Mounting a
/// filesystem runs the same deep generic code the note below this
/// function describes, and a task of its own would need thousands of
/// bytes that the tightest images do not have spare. This one already
/// has them, and is idle until someone types.
static BOOT: AtomicHook<fn()> = AtomicHook::new();

/// Register that work. Installed from a higher-priority task at
/// bring-up, so it is in place before this one wakes.
pub fn set_boot_hook(f: fn()) {
    BOOT.set(f);
}

/// Lists the programs a bare word could name, as `(name, where)`.
///
/// A hook because the search path is the platform's: this crate knows
/// what is linked into it and nothing about what is on a volume.
pub type ProgramLister = fn(&mut dyn FnMut(&str, &str));

static PROGRAMS: AtomicHook<ProgramLister> = AtomicHook::new();

/// Publish how to enumerate programs, for `help` and for completing a
/// first word.
pub fn set_program_lister(f: ProgramLister) {
    PROGRAMS.set(f);
}

fn shell_main(_: usize) {
    // Small grace so AMP peers' boot lines land above the first prompt.
    sched::sleep_ms(300);
    if let Some(f) = BOOT.get() {
        f();
    }
    kprintln!("ThyraOS shell, type 'help'");
    serve("thyra> ", console::stdin_read, console::stdin_try_read);
}

// Self-register the shell task on the console-owning core.
// 24 KiB. The filesystem write paths (cp's copy loop over create,
// entry search and alias scan) are deep call chains of generic code,
// monomorphized into the (unoptimized) image at debug opt-level:
// measured on the XMC4700, one cp ran the high-water mark to 16.3 KiB
// and 8 KiB overflowed into the guard immediately. Debug builds are
// what every bench board runs, so the stack pays for them.
static SHELL_TASK: Task<24576> = Task::new();

pub fn spawn_hook(core: CoreId, cluster: ClusterId) {
    if Placement::core(0).matches(core, cluster) {
        SHELL_TASK
            .spawn_arg("shell", 2, shell_main, 0)
            .expect("spawn shell");
    }
}

// The shell is a default app (init): an image (or board) selects it by
// `thyra_kernel::default_app!("shell", thyra_shell::spawn_hook)`. It does
// not self-register, so linking it (the platform pulls it for the
// completer) does not force it to be the init; that keeps the default
// app swappable for a GUI shell or a custom app. See ADR 0001.

