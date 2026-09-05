//! ThyraOS platform services: the file/device namespace and userland.
//!
//! One namespace over three layers plus a RAM-backed one: `/dev` is the
//! device registry (what came up), `/dt` the firmware-passed device
//! tree (what exists), `/mnt` the mounted FAT volumes, and `/rom` the
//! image's built-in programs. On top sit the Unix file commands
//! (`ls`, `cat`, `cp`, `mv`, `rm`, `mkdir`, `rmdir`, `mount`, `umount`,
//! `mkfs`, `df`, `cd`, `pwd`, `fsum`), program execution (an
//! unrecognized word is looked up as a file and loaded), and tab
//! completion. Board-independent: linking the crate (any reference into
//! it) pulls in its commands and its hook-installer task, so a usable
//! shell needs nothing more than the link.
//!

#![no_std]

use thyra_kernel::prelude::*;

pub mod comm;
mod amp;
pub use amp::{ctl_ask, probe_peer};

/// Referencing any symbol of this crate pulls its whole object (one
/// codegen unit), so its command! and #[task] registrations link. An
/// image with a shell references this to anchor the crate.
pub fn anchor() {}

#[cfg(any(feature = "eth-stm32h7", feature = "eth-xmc4"))]
mod net;

// ---- device tree (firmware-passed FDT) -------------------------------------

thyra_kernel::command!("peek", "peek <hexaddr> [words]: read memory (faults kill the shell)", |args| {
    let mut it = args.trim().split_whitespace();
    let addr = it
        .next()
        .and_then(|s| usize::from_str_radix(s.trim_start_matches("0x"), 16).ok());
    let Some(a) = addr else {
        return kprintln!("usage: peek <hexaddr> [words]");
    };
    let n: usize = it.next().and_then(|s| s.parse().ok()).unwrap_or(1).min(64);
    for i in 0..n {
        let addr = a + 4 * i;
        let v = unsafe { core::ptr::read_volatile(addr as *const u32) };
        kprintln!("  {addr:#010x}: {v:08x}");
    }
});

thyra_kernel::command!("poke", "poke <hexaddr> <hexval>: write one word (no seatbelt)", |args| {
    let mut it = args.trim().split_whitespace();
    let addr = it
        .next()
        .and_then(|s| usize::from_str_radix(s.trim_start_matches("0x"), 16).ok());
    let val = it
        .next()
        .and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok());
    let (Some(a), Some(v)) = (addr, val) else {
        return kprintln!("usage: poke <hexaddr> <hexval>");
    };
    unsafe { core::ptr::write_volatile(a as *mut u32, v) };
    let back = unsafe { core::ptr::read_volatile(a as *const u32) };
    kprintln!("  {a:#010x} <- {v:08x} (reads back {back:08x})");
});

thyra_kernel::command!("dt", "dt [ls|cat <path>]: the firmware-passed device tree", |args| {
    let Some(addr) = thyra_kernel::dtb_addr() else {
        return kprintln!("no device tree was passed to this kernel");
    };
    // SAFETY: the address came from the boot register; from_addr
    // validates the header before trusting any of it.
    let fdt = match unsafe { thyra_fdt::Fdt::from_addr(addr) } {
        Err(e) => return kprintln!("dtb at {addr:#x}: parse failed ({e:?})"),
        Ok(f) => f,
    };
    let mut w = args.split_whitespace();
    let r = match (w.next(), w.next()) {
        (None, _) => dt_info(&fdt, addr),
        (Some("ls"), path) => dt_ls(&fdt, path.unwrap_or("/")),
        (Some("cat"), Some(path)) => dt_cat(&fdt, path),
        _ => {
            kprintln!("usage: dt | dt ls [path] | dt cat <path>");
            Ok(())
        }
    };
    if let Err(e) = r {
        kprintln!("dt: malformed tree ({e:?})");
    }
});

fn dt_info(fdt: &thyra_fdt::Fdt, addr: usize) -> Result<(), thyra_fdt::FdtError> {
    let root = fdt.root()?;
    let mut nodes = 0;
    fdt.walk(|_, _| {
        nodes += 1;
        true
    })?;
    kprintln!("dtb at {addr:#x}, {} bytes, {nodes} nodes", fdt.total_size());
    if let Some(c) = root.prop_str("compatible")? {
        kprintln!("root compatible: {c}");
    }
    if let Some(m) = root.prop_str("model")? {
        kprintln!("model: {m}");
    }
    Ok(())
}

fn dt_ls(fdt: &thyra_fdt::Fdt, path: &str) -> Result<(), thyra_fdt::FdtError> {
    let Some(node) = fdt.find(path)? else {
        return Ok(kprintln!("dt: no node '{path}'"));
    };
    let mut children = node.children();
    while let Some(c) = children.next()? {
        kprintln!("  {}/", c.name());
    }
    let mut props = node.properties();
    while let Some(p) = props.next()? {
        kprintln!("  {} ({} bytes)", p.name, p.data.len());
    }
    Ok(())
}

fn dt_cat(fdt: &thyra_fdt::Fdt, path: &str) -> Result<(), thyra_fdt::FdtError> {
    if let Some(node) = fdt.find(path)? {
        let mut props = node.properties();
        while let Some(p) = props.next()? {
            kprint!("  {} = ", p.name);
            print_prop(p.data);
            kprintln!("");
        }
        return Ok(());
    }
    // Not a node; `ls` lists properties as entries, so catting one
    // must work too: try the last component as a property of the
    // parent node.
    if let Some((parent, name)) = path.rsplit_once('/') {
        let parent = if parent.is_empty() { "/" } else { parent };
        if let Some(node) = fdt.find(parent)? {
            if let Some(data) = node.prop(name)? {
                kprint!("{name} = ");
                print_prop(data);
                kprintln!("");
                return Ok(());
            }
        }
    }
    Ok(kprintln!("dt: no node or property '{path}'"))
}

/// Render a property the way dtc would: empty, string list, u32 cells,
/// or raw hex as a last resort.
fn print_prop(data: &[u8]) {
    if data.is_empty() {
        return kprint!("true");
    }
    let stringy = *data.last().unwrap() == 0
        && data[..data.len() - 1]
            .split(|&b| b == 0)
            .all(|s| !s.is_empty() && s.iter().all(|&b| (0x20..0x7F).contains(&b)));
    if stringy {
        for (i, s) in data[..data.len() - 1].split(|&b| b == 0).enumerate() {
            let s = core::str::from_utf8(s).unwrap_or("?");
            kprint!("{}\"{s}\"", if i > 0 { ", " } else { "" });
        }
        return;
    }
    if data.len() % 4 == 0 && data.len() <= 64 {
        kprint!("<");
        for (i, c) in data.chunks_exact(4).enumerate() {
            let v = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
            kprint!("{}{v:#x}", if i > 0 { " " } else { "" });
        }
        return kprint!(">");
    }
    kprint!("[{} bytes]", data.len());
}

// ---- loadable applications --------------------------------------------------
//
// hello is a SEPARATE crate (examples/hello-app), linked only against
// thyra-api, converted by xtask into the relocatable TAP2 format and
// embedded here so every target can prove the loader; the DISCO's
// mkfs additionally bakes it into the FAT volume so `run` can load it
// from disk, the full story.

static HELLO_TAPP: &[u8] = include_bytes!(env!("THYRA_TAPP"));
static TOP_TAPP: &[u8] = include_bytes!(env!("THYRA_TAPP_TOP"));

/// The image's built-in files, served read-only under `/rom`: how a
/// freshly formatted volume gets its first content (`cp /rom/hello
/// /mnt/...`) now that mkfs formats and nothing more.
static ROM_FILES: &[(&str, &[u8])] = &[("hello", HELLO_TAPP), ("top", TOP_TAPP)];

fn rom_file(path: &str) -> Option<&'static [u8]> {
    let name = path.strip_prefix("/rom/")?;
    ROM_FILES.iter().find(|(n, _)| *n == name).map(|(_, d)| *d)
}


/// The command fallback: an unrecognized word is looked up on the
/// mounted volumes and, if it is a TAP2 app image, executed: programs on
/// disk ARE commands. Foreground by default (the app owns the console
/// until it exits); a trailing `&` backgrounds it. Paths resolve
/// against the working directory, so `cd /mnt/emmc0` then `top` works.
fn exec_fallback(line: &str) -> bool {
    let line = line.trim();
    let (word, background) = match line.strip_suffix('&') {
        Some(p) => (p.trim_end(), true),
        None => (line, false),
    };
    if word.is_empty() || word.contains(' ') {
        return false; // apps take no arguments yet
    }
    // A bare word means "a file in the CURRENT directory", nothing
    // else: no search path, no surprises. Anything with a '/' is an
    // explicit path and gets its errors reported instead of
    // "unknown command".
    let explicit = word.contains('/');
    let Some(resolved) = resolve(word) else { return false };
    let path = resolved.as_str();
    if let Some(data) = rom_file(path) {
        // A built-in app runs straight from the image, no volume needed.
        let mut ld = thyra_kernel::loader::Loader::new();
        let name_full = path.rsplit('/').next().unwrap_or("app");
        if let Err(e) = ld.feed(data) {
            kprintln!("{word}: not runnable ({e:?})");
            return true;
        }
        let daemon = ld.is_daemon();
        return match ld.finish(name_full, 2) {
            Ok(tid) => {
                if daemon || background {
                    sched::sleep_ms(200);
                    kprintln!("{name_full}: running in the background, thread {}", tid.index());
                } else {
                    sched::join(tid);
                    thyra_kernel::loader::reap();
                }
                true
            }
            Err(e) => {
                kprintln!("{word}: {e:?}");
                true
            }
        };
    }
    if !path.starts_with("/mnt/") {
        return false;
    }
    if !explicit {
        // The word resolved through the cwd; only run it if the cwd
        // actually is a volume directory (i.e. the file sits beside
        // the user, not somewhere a stale cwd points).
        let cwd_ok = CWD.lock().as_str().starts_with("/mnt/");
        if !cwd_ok {
            return false;
        }
    }
    let name_full = path.rsplit('/').next().unwrap_or("app");
    let name = name_full.split('.').next().unwrap_or(name_full);
    let mut ld = thyra_kernel::loader::Loader::new();
    let mut ferr = None;
    let streamed = with_volume(path, |vol, inner| {
        vol.read_with(inner, |chunk| match ld.feed(chunk) {
            Ok(()) => true,
            Err(e) => {
                ferr = Some(e);
                false
            }
        })
    });
    match (streamed, ferr) {
        (Err(msg), _) => {
            if explicit {
                kprintln!("{word}: {msg}");
            }
            explicit
        }
        (Ok(Err(fs_err)), _) => {
            if explicit {
                kprintln!("{word}: {fs_err:?}");
            }
            explicit
        }
        (_, Some(e)) => {
            kprintln!("{word}: not runnable ({e:?})");
            true
        }
        (Ok(Ok(_)), None) => {
            // Daemons (self-declared in the header) never hold the
            // console; interactive apps do, unless '&' backgrounds.
            let daemon = ld.is_daemon();
            match ld.finish(name, 2) {
                Ok(tid) => {
                    if daemon || background {
                        // Let the app's start-up output land first, so
                        // the prompt returns AFTER it instead of being
                        // buried under it.
                        sched::sleep_ms(200);
                        kprintln!("{name}: running in the background, thread {}", tid.index());
                    } else {
                        sched::join(tid);
                        thyra_kernel::loader::reap();
                    }
                    true
                }
                Err(e) => {
                    kprintln!("{word}: load failed ({e:?})");
                    true
                }
            }
        }
    }
}

// ---- the path tree: /dev, /dt, /mnt ----------------------------------------
//
// One namespace over the three layers: /dev is the device registry
// (what came up), /dt the device tree (what exists, firmware-passed
// or embedded, same view), /mnt the mounted volumes. `ls`, `cat` and
// `fsum` dispatch on the first path component; boards contribute by
// registering devices, nothing here names a driver.

/// A registry block device as a `thyra-fs` disk.
#[derive(Clone, Copy)]
pub struct RegistryDisk(&'static dyn thyra_kernel::dev::Block);

impl thyra_hal::BlockDevice for RegistryDisk {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
        self.0.read(lba, buf)
    }
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
        self.0.write(lba, buf)
    }
    fn blocks(&mut self) -> u32 {
        self.0.blocks()
    }
}

struct MountEntry {
    name: [u8; 12],
    name_len: usize,
    vol: thyra_fs::Volume<RegistryDisk>,
}

impl MountEntry {
    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }
}

static MOUNT_TABLE: Mutex<[Option<MountEntry>; 2]> = Mutex::new([None, None]);

/// Drop every mount (mkfs calls this: a stale mount would read the
/// old world). Unused on boards without a formatter, hence the allow.
#[allow(dead_code)]
fn unmount_all() {
    *MOUNT_TABLE.lock() = [None, None];
}

/// Split "/mnt/<name>/rest" and run `f` on that mounted volume.
pub fn with_volume<R>(
    path: &str,
    f: impl FnOnce(&mut thyra_fs::Volume<RegistryDisk>, &str) -> R,
) -> Result<R, &'static str> {
    let rest = path.strip_prefix("/mnt/").ok_or("not under /mnt")?;
    let (name, inner) = match rest.split_once('/') {
        Some((n, i)) => (n, i),
        None => (rest, ""),
    };
    let mut table = MOUNT_TABLE.lock();
    let entry = table
        .iter_mut()
        .flatten()
        .find(|e| e.name() == name)
        .ok_or("no such mount (try `mount`)")?;
    Ok(f(&mut entry.vol, inner))
}

fn fdt() -> Option<thyra_fdt::Fdt<'static>> {
    // SAFETY: the address came from the boot register or the embedded
    // blob; from_addr validates the header before trusting any of it.
    thyra_kernel::dtb_addr().and_then(|a| unsafe { thyra_fdt::Fdt::from_addr(a) }.ok())
}

// ---- the working directory --------------------------------------------------

const PATH_MAX: usize = 96;

pub struct Cwd {
    buf: [u8; PATH_MAX],
    len: usize,
}

impl Cwd {
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("/")
    }
}

/// One per image: the console shell and the M4's remote shell live in
/// different images, so each gets its own.
static CWD: Mutex<Cwd> = Mutex::new(Cwd { buf: [b'/'; PATH_MAX], len: 1 });

/// Join `arg` onto the cwd (unless absolute) and normalize `.`, `..`
/// and duplicate slashes. Invariant: starts with '/', no trailing
/// slash except the root itself.
pub fn resolve(arg: &str) -> Option<Cwd> {
    let mut out = Cwd { buf: [0; PATH_MAX], len: 0 };
    if arg.starts_with('/') {
        out.buf[0] = b'/';
        out.len = 1;
    } else {
        let cwd = CWD.lock();
        out.buf[..cwd.len].copy_from_slice(&cwd.buf[..cwd.len]);
        out.len = cwd.len;
    }
    for comp in arg.split('/').filter(|c| !c.is_empty() && *c != ".") {
        if comp == ".." {
            while out.len > 1 && out.buf[out.len - 1] != b'/' {
                out.len -= 1;
            }
            if out.len > 1 {
                out.len -= 1; // drop the separator too, unless at root
            }
        } else {
            if out.len > 1 {
                if out.len + 1 > PATH_MAX {
                    return None;
                }
                out.buf[out.len] = b'/';
                out.len += 1;
            }
            if out.len + comp.len() > PATH_MAX {
                return None;
            }
            out.buf[out.len..out.len + comp.len()].copy_from_slice(comp.as_bytes());
            out.len += comp.len();
        }
    }
    Some(out)
}

/// Is `path` something one can stand in? (The namespace roots, a tree
/// node, a mounted volume's directory.)
fn check_dir(path: &str) -> Result<(), &'static str> {
    match path {
        "/" | "/dev" | "/dt" | "/mnt" | "/rom" => Ok(()),
        p if p.starts_with("/rom/") => Err("not a directory"),
        p if p.starts_with("/dev/") => Err("not a directory"),
        p if p.starts_with("/dt/") => {
            let fdt = fdt().ok_or("no device tree on this kernel")?;
            match fdt.find(&p["/dt".len()..]) {
                Ok(Some(_)) => Ok(()),
                Ok(None) => Err("no such node"),
                Err(_) => Err("malformed tree"),
            }
        }
        p if p.starts_with("/mnt/") => {
            match with_volume(p, |vol, inner| vol.list(inner, |_| ())) {
                Err(msg) => Err(msg),
                Ok(Err(thyra_fs::FsError::NotADirectory)) => Err("not a directory"),
                Ok(Err(thyra_fs::FsError::NotFound)) => Err("no such directory"),
                Ok(Err(_)) => Err("volume error"),
                Ok(Ok(())) => Ok(()),
            }
        }
        _ => Err("no such path"),
    }
}

thyra_kernel::command!("cd", "cd [path]: change directory (.. and relative paths work)", |args| {
    let target = args.trim();
    let resolved = match resolve(if target.is_empty() { "/" } else { target }) {
        Some(r) => r,
        None => return kprintln!("cd: path too long"),
    };
    match check_dir(resolved.as_str()) {
        Err(msg) => kprintln!("cd: {}: {msg}", resolved.as_str()),
        Ok(()) => *CWD.lock() = resolved,
    }
});

thyra_kernel::command!("pwd", "print the working directory", |_| {
    kprintln!("{}", CWD.lock().as_str());
});

// ---- tab completion over the tree -------------------------------------------

/// Argument completion. Commands whose argument is a NAME (a device,
/// a mount) complete from the relevant registry; every other argument
/// completes as a path, whatever the command: the shell cannot know
/// each command's grammar, but "an argument is usually a path" is the
/// Unix default and costs nothing when wrong (no candidates, no
/// completion). Candidates replace the word as typed, so relative
/// paths stay relative.
fn path_complete(line: &str, word: &str, emit: &mut dyn FnMut(&str)) {
    match line.split_whitespace().next().unwrap_or("") {
        "mount" | "mkfs" => thyra_kernel::dev::for_each(|d| {
            if d.name.starts_with(word) {
                emit(d.name);
            }
        }),
        "umount" => {
            for e in MOUNT_TABLE.lock().iter().flatten() {
                if e.name().starts_with(word) {
                    emit(e.name());
                }
            }
        }
        cmd => complete_path(cmd, word, emit),
    }
}

fn complete_path(cmd: &str, word: &str, emit: &mut dyn FnMut(&str)) {
    // Split the word into the directory part as typed (kept verbatim in
    // every candidate) and the partial final component being completed.
    let (typed_dir, partial) = match word.rsplit_once('/') {
        Some((d, p)) => (&word[..d.len() + 1], p),
        None => ("", word),
    };
    let Some(dir_abs) = resolve(typed_dir) else { return };
    let mut push = |name: &str, dir: bool| {
        if !name.starts_with(partial) || name == "." || name == ".." {
            return;
        }
        let mut buf = [0u8; 160];
        let mut l = 0;
        for part in [typed_dir, name, if dir { "/" } else { "" }] {
            let b = part.as_bytes();
            if l + b.len() > buf.len() {
                return;
            }
            buf[l..l + b.len()].copy_from_slice(b);
            l += b.len();
        }
        if let Ok(s) = core::str::from_utf8(&buf[..l]) {
            emit(s);
        }
    };
    match dir_abs.as_str().trim_end_matches('/') {
        "" => {
            push("dev", true);
            push("dt", true);
            push("mnt", true);
            push("rom", true);
        }
        "/rom" => {
            for (name, _) in ROM_FILES {
                push(name, false);
            }
        }
        "/dev" => thyra_kernel::dev::for_each(|d| push(d.name, false)),
        "/mnt" => {
            for e in MOUNT_TABLE.lock().iter().flatten() {
                push(e.name(), true);
            }
        }
        p if p == "/dt" || p.starts_with("/dt/") => {
            let Some(fdt) = fdt() else { return };
            let node_path = &p["/dt".len()..];
            let node_path = if node_path.is_empty() { "/" } else { node_path };
            let Ok(Some(node)) = fdt.find(node_path) else { return };
            let mut children = node.children();
            while let Ok(Some(c)) = children.next() {
                push(c.name(), true);
            }
            if cmd == "cat" {
                // Properties are cattable, so they complete there too.
                let mut props = node.properties();
                while let Ok(Some(pr)) = props.next() {
                    push(pr.name, false);
                }
            }
        }
        p if p.starts_with("/mnt/") => {
            let _ = with_volume(p, |vol, inner| {
                let _ = vol.list(inner, |e| push(e.name(), e.is_dir));
            });
        }
        _ => {}
    }
}

/// Install the completer on whichever core this image runs, so the
/// M4's remote shell completes too.
#[task(name = "tabcomp", prio = 1, stack = 2048, on = cores(0, 1))]
fn tabcomp(_: usize) {
    thyra_kernel::shell::set_completer(path_complete);
    thyra_kernel::shell::set_command_fallback(exec_fallback);
}

thyra_kernel::command!("mount", "mount [dev]: mount a block device at /mnt/<dev>", |args| {
    use thyra_kernel::dev;
    let dev = match args.trim() {
        "" => dev::first(dev::Class::Block),
        name => dev::by_name(name),
    };
    let Some(dev) = dev else {
        return kprintln!("no such block device (see `ls /dev`)");
    };
    let Some(ops) = dev.block else {
        return kprintln!("{}: not a block device", dev.name);
    };
    let mut table = MOUNT_TABLE.lock();
    if table.iter().flatten().any(|e| e.name() == dev.name) {
        return kprintln!("{} is already mounted at /mnt/{}", dev.name, dev.name);
    }
    let Some(slot) = table.iter_mut().find(|s| s.is_none()) else {
        return kprintln!("mount table full");
    };
    match thyra_fs::Volume::mount(RegistryDisk(ops)) {
        Err(e) => kprintln!("mount {}: {e:?}", dev.name),
        Ok(vol) => {
            let mut name = [0u8; 12];
            let len = dev.name.len().min(12);
            name[..len].copy_from_slice(&dev.name.as_bytes()[..len]);
            kprintln!(
                "mounted {} '{}' at /mnt/{} ({} clusters)",
                match vol.kind() {
                    thyra_fs::FatKind::Fat16 => "FAT16",
                    thyra_fs::FatKind::Fat32 => "FAT32",
                },
                vol.label(),
                dev.name,
                fmt_size(vol.cluster_bytes() as u64)
            );
            *slot = Some(MountEntry { name, name_len: len, vol });
        }
    }
});

thyra_kernel::command!("umount", "umount <name>: unmount /mnt/<name>", |args| {
    let name = args.trim();
    let mut table = MOUNT_TABLE.lock();
    match table.iter_mut().find(|e| e.as_ref().is_some_and(|e| e.name() == name)) {
        Some(slot) => {
            *slot = None;
            kprintln!("unmounted /mnt/{name}");
        }
        None => kprintln!("no such mount"),
    }
});

thyra_kernel::command!("mkfs", "mkfs <dev> yes: format <dev> as an empty FAT16 volume (DESTROYS it)", |args| {
    // The target is always named: a board with an SD slot AND a NOR
    // flash must never guess which one dies. Write policy stays with
    // the device: a read-only registration (the XMC's sd0) refuses the
    // first block and mkfs reports it.
    let mut words = args.split_whitespace();
    let (Some(name), confirm) = (words.next(), words.next()) else {
        return kprintln!("usage: mkfs <dev> yes (see `ls /dev`)");
    };
    let Some(dev) = thyra_kernel::dev::by_name(name) else {
        return kprintln!("no such device '{name}' (see `ls /dev`)");
    };
    let Some(ops) = dev.block else {
        return kprintln!("{}: not a block device", dev.name);
    };
    if confirm != Some("yes") {
        return kprintln!("this overwrites {} entirely. `mkfs {} yes` if you mean it", dev.name, dev.name);
    }
    let blocks = ops.blocks();
    if blocks == 0 {
        return kprintln!("mkfs {}: device will not state its size", dev.name);
    }
    unmount_all(); // a stale mount would read the old world
    match thyra_fs::mkfs::mkfs(&mut RegistryDisk(ops), blocks) {
        Err(e) => kprintln!("mkfs {}: failed ({e:?})", dev.name),
        Ok(()) => kprintln!(
            "empty FAT16 volume on {} ({} blocks); `mount {}`, then `cp /rom/...` to populate",
            dev.name, blocks, dev.name
        ),
    }
});

/// Human sizes the way `df -h` writes them: one decimal below 10.
/// Renders through `f.pad` so `{:>6}`-style column widths hold.
fn fmt_size(bytes: u64) -> impl core::fmt::Display {
    struct H(u64);
    impl core::fmt::Display for H {
        fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
            let (val, unit) = match self.0 {
                b if b >= 1 << 30 => (b * 10 >> 30, "G"),
                b if b >= 1 << 20 => (b * 10 >> 20, "M"),
                b if b >= 1 << 10 => (b * 10 >> 10, "K"),
                b => (b * 10, "B"),
            };
            let mut buf = [0u8; 12];
            let mut c = SmallCell { buf: &mut buf, len: 0 };
            use core::fmt::Write;
            if val < 100 {
                let _ = write!(c, "{}.{}{}", val / 10, val % 10, unit);
            } else {
                let _ = write!(c, "{}{}", val / 10, unit);
            }
            let len = c.len;
            f.pad(core::str::from_utf8(&buf[..len]).unwrap_or("?"))
        }
    }
    H(bytes)
}

/// Borrowed write-into-buffer helper for padded custom Display impls.
struct SmallCell<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl core::fmt::Write for SmallCell<'_> {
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

thyra_kernel::command!("df", "df: free space on every mounted volume", |_| {
    let mut table = MOUNT_TABLE.lock();
    let (mut n, mut tsize, mut tused) = (0u32, 0u64, 0u64);
    kprintln!("{:<10} {:>6} {:>6} {:>6} {:>4}  mounted on", "volume", "size", "used", "avail", "use%");
    for e in table.iter_mut().flatten() {
        let cb = e.vol.cluster_bytes() as u64;
        let total = e.vol.total_data_clusters() as u64 * cb;
        let free = match e.vol.free_clusters() {
            Ok(f) => f as u64 * cb,
            Err(err) => return kprintln!("df: {}: {err:?}", e.name()),
        };
        let used = total - free;
        let pct = if total > 0 { used * 100 / total } else { 0 };
        kprintln!(
            "{:<10} {:>6} {:>6} {:>6} {:>3}%  /mnt/{}",
            e.name(),
            fmt_size(total),
            fmt_size(used),
            fmt_size(free),
            pct,
            e.name(),
        );
        n += 1;
        tsize += total;
        tused += used;
    }
    if n == 0 {
        kprintln!("(nothing mounted; try `mount`)");
    } else if n > 1 {
        kprintln!(
            "{:<10} {:>6} {:>6} {:>6} {:>3}%",
            "total",
            fmt_size(tsize),
            fmt_size(tused),
            fmt_size(tsize - tused),
            if tsize > 0 { tused * 100 / tsize } else { 0 },
        );
    }
});

/// Volume name + inner path of an `/mnt/...` path.
fn mnt_split(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/mnt/")?;
    Some(match rest.split_once('/') {
        Some((n, i)) => (n, i),
        None => (rest, ""),
    })
}

/// Copy `src` (an `/mnt` file or a `/rom` built-in) to `dst` under
/// `/mnt`. A `dst` naming an existing directory receives the file
/// under its source name, like Unix cp.
fn do_cp(src: &str, dst: &str) -> Result<u32, &'static str> {
    // Resolve "into a directory" up front: append the source's base
    // name when dst is a directory (or a volume root).
    let mut joined = [0u8; PATH_MAX];
    let mut jlen = 0usize;
    let dst_is_dir = with_volume(dst, |vol, inner| {
        inner.is_empty() || matches!(vol.list(inner, |_| ()), Ok(()))
    })
    .unwrap_or(false);
    let dst = if dst_is_dir {
        let base = src.rsplit('/').next().unwrap_or("");
        for part in [dst, "/", base] {
            if jlen + part.len() > PATH_MAX {
                return Err("path too long");
            }
            joined[jlen..jlen + part.len()].copy_from_slice(part.as_bytes());
            jlen += part.len();
        }
        core::str::from_utf8(&joined[..jlen]).map_err(|_| "bad path")?
    } else {
        dst
    };
    let (dname, dinner) = mnt_split(dst).ok_or("destination must be under /mnt")?;

    if let Some(rom) = rom_file(src) {
        let mut table = MOUNT_TABLE.lock();
        let e = table
            .iter_mut()
            .flatten()
            .find(|e| e.name() == dname)
            .ok_or("no such mount (try `mount`)")?;
        let mut w = e.vol.create(dinner).map_err(copy_err)?;
        w.write(&mut e.vol, rom).map_err(copy_err)?;
        return w.finish(&mut e.vol).map_err(copy_err);
    }

    let (sname, sinner) = mnt_split(src).ok_or("source must be under /mnt or /rom")?;
    let mut table = MOUNT_TABLE.lock();
    if sname == dname {
        let e = table
            .iter_mut()
            .flatten()
            .find(|e| e.name() == sname)
            .ok_or("no such mount (try `mount`)")?;
        if sinner.eq_ignore_ascii_case(dinner) {
            return Err("source and destination are the same file");
        }
        return e.vol.copy(sinner, dinner).map_err(copy_err);
    }
    // Different volumes: name the missing one before borrowing both
    // (a typo'd volume should say so, not shrug about "both").
    if !table.iter().flatten().any(|e| e.name() == sname) {
        return Err("source volume is not mounted (see `mount`)");
    }
    if !table.iter().flatten().any(|e| e.name() == dname) {
        return Err("destination volume is not mounted (see `mount`)");
    }
    // Split the (two-slot) mount table so both sides are borrowed at
    // once, and stream reader into writer.
    let (a, b) = table.split_at_mut(1);
    let (se, de) = match (a[0].as_mut(), b[0].as_mut()) {
        (Some(x), Some(y)) if x.name() == sname && y.name() == dname => (x, y),
        (Some(x), Some(y)) if y.name() == sname && x.name() == dname => (y, x),
        _ => return Err("volumes must be mounted"),
    };
    let mut w = de.vol.create(dinner).map_err(copy_err)?;
    let mut werr = None;
    se.vol
        .read_with(sinner, |chunk| match w.write(&mut de.vol, chunk) {
            Ok(()) => true,
            Err(e) => {
                werr = Some(e);
                false
            }
        })
        .map_err(copy_err)?;
    if let Some(e) = werr {
        return Err(copy_err(e));
    }
    w.finish(&mut de.vol).map_err(copy_err)
}

fn copy_err(e: thyra_fs::FsError) -> &'static str {
    match e {
        thyra_fs::FsError::NotFound => "no such file",
        thyra_fs::FsError::IsADirectory => "is a directory",
        thyra_fs::FsError::NotADirectory => "not a directory",
        thyra_fs::FsError::Full => "no space left",
        thyra_fs::FsError::NotEmpty => "directory not empty",
        // The device said no, not the filesystem: the XMC's sd0
        // refuses all writes by policy (the slot holds the user's own
        // card; see the board README).
        thyra_fs::FsError::Io(thyra_hal::BusError::Nack) => "device is read-only",
        thyra_fs::FsError::Io(_) => "I/O error",
        _ => "filesystem error",
    }
}

thyra_kernel::command!("cp", "cp <src> <dst>: copy a file (/rom or /mnt to /mnt)", |args| {
    let mut w = args.split_whitespace();
    let (Some(s), Some(d), None) = (w.next(), w.next(), w.next()) else {
        return kprintln!("usage: cp <src> <dst>");
    };
    let (Some(src), Some(dst)) = (resolve(s), resolve(d)) else {
        return kprintln!("cp: path too long");
    };
    match do_cp(src.as_str(), dst.as_str()) {
        Err(e) => kprintln!("cp: {e}"),
        Ok(bytes) => kprintln!("{bytes} bytes copied"),
    }
});

thyra_kernel::command!("mv", "mv <src> <dst>: move or rename a file", |args| {
    let mut w = args.split_whitespace();
    let (Some(s), Some(d), None) = (w.next(), w.next(), w.next()) else {
        return kprintln!("usage: mv <src> <dst>");
    };
    let (Some(src), Some(dst)) = (resolve(s), resolve(d)) else {
        return kprintln!("mv: path too long");
    };
    let (src, dst) = (src.as_str(), dst.as_str());
    let (Some((sname, sinner)), Some((dname, _))) = (mnt_split(src), mnt_split(dst)) else {
        return kprintln!("mv: both paths must be under /mnt");
    };
    let _ = sinner;
    if sname == dname {
        // Same volume: a rename, no data movement.
        let din = mnt_split(dst).map(|(_, i)| i).unwrap_or("");
        return match with_volume(src, |vol, sin| vol.rename(sin, din)) {
            Err(msg) => kprintln!("mv: {msg}"),
            Ok(Err(e)) => kprintln!("mv: {}", copy_err(e)),
            Ok(Ok(())) => {}
        };
    }
    // Cross-volume: copy, then delete the source.
    match do_cp(src, dst) {
        Err(e) => kprintln!("mv: {e}"),
        Ok(_) => match with_volume(src, |vol, inner| vol.remove(inner)) {
            Err(msg) => kprintln!("mv: copied, but: {msg}"),
            Ok(Err(e)) => kprintln!("mv: copied, but: {}", copy_err(e)),
            Ok(Ok(())) => {}
        },
    }
});

thyra_kernel::command!("rm", "rm <file>: delete a file", |args| {
    let Some(p) = resolve(args.trim()) else {
        return kprintln!("rm: path too long");
    };
    match with_volume(p.as_str(), |vol, inner| vol.remove(inner)) {
        Err(msg) => kprintln!("rm: {msg}"),
        Ok(Err(thyra_fs::FsError::IsADirectory)) => kprintln!("rm: is a directory (try rmdir)"),
        Ok(Err(e)) => kprintln!("rm: {}", copy_err(e)),
        Ok(Ok(())) => {}
    }
});

thyra_kernel::command!("mkdir", "mkdir <dir>: create a directory", |args| {
    let Some(p) = resolve(args.trim()) else {
        return kprintln!("mkdir: path too long");
    };
    match with_volume(p.as_str(), |vol, inner| vol.mkdir(inner)) {
        Err(msg) => kprintln!("mkdir: {msg}"),
        Ok(Err(e)) => kprintln!("mkdir: {}", copy_err(e)),
        Ok(Ok(())) => {}
    }
});

thyra_kernel::command!("rmdir", "rmdir <dir>: remove an empty directory", |args| {
    let Some(p) = resolve(args.trim()) else {
        return kprintln!("rmdir: path too long");
    };
    match with_volume(p.as_str(), |vol, inner| vol.rmdir(inner)) {
        Err(msg) => kprintln!("rmdir: {msg}"),
        Ok(Err(e)) => kprintln!("rmdir: {}", copy_err(e)),
        Ok(Ok(())) => {}
    }
});

thyra_kernel::command!("ls", "ls [path]: list /dev, /dt, /mnt and files", |args| {
    let Some(resolved) = resolve(args.trim()) else {
        return kprintln!("ls: path too long");
    };
    let path = resolved.as_str();
    match path.trim_end_matches('/') {
        "" => {
            kprintln!("  dev/");
            kprintln!("  dt/");
            kprintln!("  mnt/");
            kprintln!("  rom/");
        }
        "/rom" => {
            for (name, data) in ROM_FILES {
                kprintln!("  {:>9}  {}", data.len(), name);
            }
        }
        "/dev" => {
            let mut n = 0;
            thyra_kernel::dev::for_each(|d| {
                kprintln!("  {:<10} {:<8} {}", d.name, d.class.as_str(), d.info);
                n += 1;
            });
            if n == 0 {
                kprintln!("  (no devices registered on this core)");
            }
        }
        "/mnt" => {
            let table = MOUNT_TABLE.lock();
            let mut n = 0;
            for e in table.iter().flatten() {
                kprintln!("  {}/", e.name());
                n += 1;
            }
            if n == 0 {
                kprintln!("  (nothing mounted; try `mount`)");
            }
        }
        p if p == "/dt" || p.starts_with("/dt/") => {
            let Some(fdt) = fdt() else {
                return kprintln!("no device tree on this kernel");
            };
            let node = p.strip_prefix("/dt").unwrap_or("/");
            if let Err(e) = dt_ls(&fdt, if node.is_empty() { "/" } else { node }) {
                kprintln!("ls: malformed tree ({e:?})");
            }
        }
        p if p.starts_with("/mnt/") => {
            match with_volume(p, |vol, inner| {
                vol.list(inner, |e| {
                    kprintln!("  {:>9}  {}{}", e.size, e.name(), if e.is_dir { "/" } else { "" });
                })
            }) {
                Err(msg) => kprintln!("ls: {msg}"),
                Ok(Err(e)) => kprintln!("ls: {e:?}"),
                Ok(Ok(())) => {}
            }
        }
        _ => kprintln!("ls: no such path (try /, /dev, /dt, /mnt, /rom)"),
    }
});

thyra_kernel::command!("cat", "cat <path>: a file, a device, a tree node", |args| {
    if args.trim().is_empty() {
        return kprintln!("usage: cat </dev/x | /dt/node | /mnt/vol/file>");
    }
    let Some(resolved) = resolve(args.trim()) else {
        return kprintln!("cat: path too long");
    };
    let path = resolved.as_str();
    if let Some(name) = path.strip_prefix("/dev/") {
        return match thyra_kernel::dev::by_name(name.trim_end_matches('/')) {
            Some(d) => kprintln!("{} ({}): {}", d.name, d.class.as_str(), d.info),
            None => kprintln!("cat: no such device"),
        };
    }
    if path.starts_with("/rom/") {
        return match rom_file(path) {
            Some(data) => {
                print_bytes(&data[..data.len().min(4096)]);
                kprintln!("");
            }
            None => kprintln!("cat: no such built-in (see `ls /rom`)"),
        };
    }
    if let Some(node) = path.strip_prefix("/dt") {
        let Some(fdt) = fdt() else {
            return kprintln!("no device tree on this kernel");
        };
        let node = if node.is_empty() { "/" } else { node };
        if let Err(e) = dt_cat(&fdt, node) {
            kprintln!("cat: malformed tree ({e:?})");
        }
        return;
    }
    const CAP: usize = 4096;
    let mut shown = 0usize;
    match with_volume(path, |vol, inner| {
        vol.read_with(inner, |chunk| {
            let take = chunk.len().min(CAP - shown);
            print_bytes(&chunk[..take]);
            shown += take;
            shown < CAP
        })
    }) {
        Err(msg) => kprintln!("cat: {msg}"),
        Ok(Err(e)) => kprintln!("cat: {e:?}"),
        Ok(Ok(size)) => {
            if (size as usize) > shown {
                kprintln!("... ({size} bytes total, first {shown} shown)");
            }
        }
    }
});

thyra_kernel::command!("fsum", "fsum <file>: FNV-1a checksum (under /mnt)", |args| {
    if args.trim().is_empty() {
        return kprintln!("usage: fsum /mnt/<vol>/<file>");
    }
    let Some(resolved) = resolve(args.trim()) else {
        return kprintln!("fsum: path too long");
    };
    let path = resolved.as_str();
    let mut hash: u32 = 0x811C_9DC5;
    let mut bytes = 0usize;
    if path.starts_with("/rom/") {
        return match rom_file(path) {
            Some(data) => {
                for &b in data {
                    hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
                }
                kprintln!("fnv1a {hash:#010x}, {} bytes", data.len());
            }
            None => kprintln!("fsum: no such built-in (see `ls /rom`)"),
        };
    }
    match with_volume(path, |vol, inner| {
        vol.read_with(inner, |chunk| {
            for &b in chunk {
                hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
            }
            bytes += chunk.len();
            true
        })
    }) {
        Err(msg) => kprintln!("fsum: {msg}"),
        Ok(Err(e)) => kprintln!("fsum: {e:?}"),
        Ok(Ok(size)) => kprintln!("fnv1a {hash:#010x}, {bytes} bytes (dir says {size})"),
    }
});

/// Print file bytes: text passes through, anything else shows as '.'
/// (the console is not the place for raw binary).
fn print_bytes(chunk: &[u8]) {
    for &b in chunk {
        match b {
            b'\n' => kprintln!(""),
            b'\r' => {}
            0x20..=0x7E | b'\t' => kprint!("{}", b as char),
            _ => kprint!("."),
        }
    }
}

