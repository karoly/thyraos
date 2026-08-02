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

command!("uptime", "ticks since boot", |_| {
    let t = timer::ticks();
    kprintln!("up {} s ({} ticks at {} Hz)", t / timer::TICK_HZ as u32, t, timer::TICK_HZ);
});

command!("ps", "thread table (this core)", |_| {
    kprintln!("  id name                 state     prio");
    sched::threads(|id, name, state, prio, base| {
        if prio == base {
            kprintln!("  {:>2} {name:<20} {state:<9} {prio}", id.index());
        } else {
            kprintln!("  {:>2} {name:<20} {state:<9} {prio} (base {base})", id.index());
        }
    });
});

command!("free", "stack high-water marks", |_| {
    kprintln!("  id name                 stack used/total");
    sched::threads(|id, name, _s, _p, _b| match sched::stack_usage(id) {
        Some((used, total)) => kprintln!("  {:>2} {name:<20} {used:>5}/{total} bytes", id.index()),
        None => kprintln!("  {:>2} {name:<20}     -/- (boot stack)", id.index()),
    });
});

command!("kill", "kill <id>: terminate a thread", |args| {
    match args.parse::<usize>() {
        Err(_) => kprintln!("usage: kill <id>"),
        Ok(id) => match sched::kill(sched::ThreadId::from_index(id)) {
            Ok(()) => kprintln!("thread {id} killed"),
            Err(e) => kprintln!("kill {id}: {e}"),
        },
    }
});

command!("heartbeat", "heartbeat on|off", |args| match args {
    "on" => timer::set_heartbeat(true),
    "off" => timer::set_heartbeat(false),
    _ => kprintln!("usage: heartbeat on|off"),
});

static VICTIM: Task<2048> = Task::new();

fn deep(n: u32) -> u32 {
    let pad = core::hint::black_box([n; 24]);
    if n == 0 {
        pad[0]
    } else {
        pad[0].wrapping_add(deep(n - 1))
    }
}

command!("overflow", "(test) a victim thread overflows its stack guard", |_| {
    kprintln!("spawning a sacrificial thread that recurses into its stack guard...");
    fn victim_main() {
        let _ = core::hint::black_box(deep(1_000_000));
    }
    match VICTIM.spawn("victim", 3, victim_main) {
        Ok(id) => {
            sched::join(id);
            VICTIM.release();
            kprintln!("victim terminated and reaped; the kernel never blinked");
        }
        Err(e) => kprintln!("spawn failed: {e:?}"),
    }
});

// ---- the shell task --------------------------------------------------------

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
    kprintln!("unknown command '{word}' (try: help)");
}

/// Run a shell session forever: `read` supplies keystrokes (blocking),
/// output goes to the console — which on a remote AMP core means the log
/// ring, so a peer-driven shell needs nothing more than a byte channel
/// for its input (see the shell example's `connect`).
pub fn serve(prompt: &str, read: fn() -> u8) -> ! {
    let mut line = [0u8; 128];
    let mut len = 0;
    kprint!("{prompt}");
    loop {
        let b = read();
        match b {
            b'\r' | b'\n' => {
                kprintln!("");
                execute(core::str::from_utf8(&line[..len]).unwrap_or(""));
                len = 0;
                kprint!("{prompt}");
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
            _ => {}
        }
    }
}

fn shell_main(_: usize) {
    // Small grace so AMP peers' boot lines land above the first prompt.
    sched::sleep_ms(300);
    kprintln!("ThyraOS shell — type 'help'");
    serve("thyra> ", console::stdin_read);
}

// Self-register the shell task on the console-owning core.
static SHELL_TASK: Task<8192> = Task::new();

fn spawn_hook(core: CoreId, cluster: ClusterId) {
    if Placement::Core(CoreId(0)).matches(core, cluster) {
        SHELL_TASK
            .spawn_arg("shell", 2, shell_main, 0)
            .expect("spawn shell");
    }
}

#[link_section = ".thyra_tasks"]
#[used]
static REGISTRATION: fn(CoreId, ClusterId) = spawn_hook;
