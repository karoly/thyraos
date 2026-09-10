//! A shell that is an application: the read-execute loop and its
//! commands run entirely over the ABI table ([`thyra_api`]), the way a
//! disk-loaded program will. An image selects it as its default app
//! with `thyra_kernel::default_app!("shell-app", thyra_app_shell::spawn_hook)`.
//!
//! The commands are the shell's own, implemented on the filesystem ABI
//! (ADR 0002): `help`, `ls`, `cat`, `write`, `rm`, `mkdir`, `rmdir`,
//! `ps`, `uptime`, `echo`, `reboot`. The extensible `command!` registry
//! that the linked diagnostic shell dispatches is a linker section an
//! app cannot see; migrating those commands to programs is a later step
//! (ADR 0001).

#![no_std]

use thyra_api::{Api, ThyraApi};
use thyra_kernel::task::{ClusterId, CoreId, Placement, Task};

const LINE_MAX: usize = 128;

/// Spawn the app-shell on the console-owning core. An image registers
/// this as its default app.
pub fn spawn_hook(core: CoreId, cluster: ClusterId) {
    // The filesystem ABI runs its work synchronously on the caller's
    // stack (there is no syscall stack switch yet), and the littlefs
    // write path is deep, so this needs the same generous stack the
    // diagnostic shell uses.
    static SHELL: Task<24576> = Task::new();
    if Placement::core(0).matches(core, cluster) {
        SHELL.spawn_arg("shell-app", 2, main, 0).expect("spawn app-shell");
    }
}

fn main(_: usize) {
    // A moment for the platform's boot tasks (the filesystem hooks) to
    // install before the first command.
    thyra_kernel::sched::sleep_ms(300);
    // Boot glue, not shell logic: mount a volume so there is something
    // under /mnt to work on. An app cannot mount over the ABI yet, and a
    // separate mount task costs a stack this RAM-tight board lacks, so
    // the mount rides this task's stack. It belongs in init, or a future
    // mount ABI call; the loop below is ABI-only.
    mount_boot_volume();
    // SAFETY: the kernel's own live table.
    let Ok(api) = (unsafe { Api::from_raw(thyra_kernel::api::table()) }) else {
        return;
    };
    run(&api);
}

/// Mount the flash device if present, else the first block device.
fn mount_boot_volume() {
    use thyra_kernel::dev::{self, Class};
    let dev = dev::by_name("flash0").or_else(|| dev::first(Class::Block));
    if let Some(d) = dev {
        let _ = thyra_platform::mounts::mounts().mount(d, thyra_platform::mounts::At::Mnt);
    }
}

/// The whole shell, over the ABI and nothing else.
fn run(api: &Api) {
    api.print("\nthyra app-shell (over the ABI). type 'help'.\n");
    let mut line = [0u8; LINE_MAX];
    let mut len = 0usize;
    prompt(api);
    loop {
        let Some(b) = api.key() else {
            api.sleep_ms(5);
            continue;
        };
        match b {
            b'\r' | b'\n' => {
                api.print("\n");
                let text = core::str::from_utf8(&line[..len]).unwrap_or("");
                execute(api, text.trim());
                len = 0;
                prompt(api);
            }
            0x08 | 0x7f => {
                if len > 0 {
                    len -= 1;
                    api.print("\x08 \x08");
                }
            }
            0x20..=0x7e => {
                if len < LINE_MAX {
                    line[len] = b;
                    len += 1;
                    // Echo the byte.
                    let ch = [b];
                    api.print(core::str::from_utf8(&ch).unwrap_or(""));
                }
            }
            _ => {}
        }
    }
}

fn prompt(api: &Api) {
    api.print("app> ");
}

fn execute(api: &Api, line: &str) {
    if line.is_empty() {
        return;
    }
    let (cmd, rest) = match line.split_once(' ') {
        Some((c, r)) => (c, r.trim()),
        None => (line, ""),
    };
    match cmd {
        "help" => api.print(
            "commands: help, echo <s>, ls <dir>, cat <file>, write <file> <text>,\n  \
             rm <file>, mkdir <dir>, rmdir <dir>, ps, uptime, reboot\n",
        ),
        "echo" => {
            api.print(rest);
            api.print("\n");
        }
        "ls" => ls(api, rest),
        "cat" => cat(api, rest),
        "write" => write_cmd(api, rest),
        "rm" => report(api, api.remove(rest)),
        "mkdir" => report(api, api.mkdir(rest)),
        "rmdir" => report(api, api.rmdir(rest)),
        "ps" => ps(api),
        "uptime" => {
            api.print("ticks: ");
            putnum(api, api.ticks());
            api.print("\n");
        }
        "reboot" => api.reboot(),
        _ => {
            api.print("unknown command '");
            api.print(cmd);
            api.print("' (try: help)\n");
        }
    }
}

fn ls(api: &Api, path: &str) {
    if path.is_empty() {
        return api.print("usage: ls <dir>\n");
    }
    let dir = match api.opendir(path) {
        Ok(d) => d,
        Err(e) => return err_line(api, e),
    };
    loop {
        match dir.next() {
            Ok(Some(e)) => {
                putnum(api, e.size);
                api.print("  ");
                api.print(e.name());
                api.print(if e.is_dir != 0 { "/\n" } else { "\n" });
            }
            Ok(None) => break,
            Err(e) => {
                err_line(api, e);
                break;
            }
        }
    }
    let _ = dir.close();
}

fn cat(api: &Api, path: &str) {
    if path.is_empty() {
        return api.print("usage: cat <file>\n");
    }
    let f = match api.open(path, thyra_api::O_READ) {
        Ok(f) => f,
        Err(e) => return err_line(api, e),
    };
    let mut buf = [0u8; 128];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => api.print(core::str::from_utf8(&buf[..n]).unwrap_or("?")),
            Err(e) => {
                err_line(api, e);
                break;
            }
        }
    }
    let _ = f.close();
}

fn write_cmd(api: &Api, rest: &str) {
    let (path, text) = match rest.split_once(' ') {
        Some((p, t)) => (p, t),
        None => return api.print("usage: write <file> <text>\n"),
    };
    let f = match api.open(path, thyra_api::O_WRITE | thyra_api::O_CREATE | thyra_api::O_TRUNC) {
        Ok(f) => f,
        Err(e) => return err_line(api, e),
    };
    let ok = f.write(text.as_bytes()).is_ok() && f.write(b"\n").is_ok();
    match (ok, f.close()) {
        (true, Ok(())) => {}
        (_, Err(e)) => err_line(api, e),
        (false, _) => api.print("write failed\n"),
    }
}

fn ps(api: &Api) {
    let info = api.sys_info();
    api.print("  id name                 state\n");
    for i in 0..info.max_threads {
        if let Some(t) = api.thread_info(i) {
            putnum(api, i);
            api.print("  ");
            api.print(t.name());
            api.print("\n");
        }
    }
}

fn report(api: &Api, r: Result<(), thyra_api::AbiError>) {
    match r {
        Ok(()) => {}
        Err(e) => err_line(api, e),
    }
}

fn err_line(api: &Api, e: thyra_api::AbiError) {
    api.print("error: ");
    api.print(err_name(e));
    api.print("\n");
}

fn err_name(e: thyra_api::AbiError) -> &'static str {
    use thyra_api::AbiError::*;
    match e {
        Inval => "bad argument",
        Handle => "no free handle",
        Timeout => "timeout",
        Unsupported => "unsupported",
        Io => "I/O error",
        NotFound => "not found",
        NotADirectory => "not a directory",
        IsADirectory => "is a directory",
        Corrupt => "corrupt",
        Full => "no space",
        NotEmpty => "directory not empty",
        NoFilesystem => "no filesystem (mount first)",
        Version => "ABI too old",
    }
}

/// Print a `u32` in decimal, over `api.print` (no allocator).
fn putnum(api: &Api, mut n: u32) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    api.print(core::str::from_utf8(&buf[i..]).unwrap_or("0"));
}

// Silence the unused import when built for host doc checks.
#[allow(unused_imports)]
use ThyraApi as _;
