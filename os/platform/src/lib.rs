//! ThyraOS platform services: the file/device namespace and userland.
//!
//! One namespace over three layers plus a RAM-backed one: `/dev` is the
//! device registry (what came up), `/sys` the device model: the tree
//! tree (what exists) and `/mnt` the mounted volumes. On top sit the
//! Unix file commands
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
pub mod mounts;
mod fsabi;
mod tree;
pub use amp::{ctl_ask, probe_peer};
pub use mounts::{mounts, with_volume, RegistryDisk};

#[cfg(test)]
extern crate std;
#[cfg(test)]
mod tests;

/// Pull this crate's `command!` and `#[task]` registrations into an
/// image that does not otherwise name it.
///
/// They are `#[used]` statics in a linker section, and `#[used]` only
/// keeps a static within the object it is in: the linker still takes an
/// object out of an rlib only when something references a symbol in it.
/// A primary image references this crate for real (its network bring-up,
/// its mounts) and gets the registrations as a side effect. A peer image
/// references nothing, and came up with no cross-core services at all:
/// the pico's M4 linked exactly one registered task where the A7 linked
/// seven, so every `ps` and `lscore` query to it went unanswered by a
/// core that was otherwise running perfectly well.
///
/// One reference is not enough either, because rustc puts each module in
/// its own codegen unit. Hence the anchor below rather than an empty
/// body: it names a symbol in the module whose registrations a peer
/// needs, and `#[used]` on a static holding it keeps the relocation that
/// makes the linker go and get that object.
pub fn anchor() {}

#[used]
static ANCHOR_AMP: fn(u8) -> Option<thyra_shell::PeerState> = amp::probe_peer;

#[cfg(any(
    feature = "eth-stm32h7",
    feature = "eth-xmc4",
    feature = "eth-mcxn",
    feature = "eth-imx7",
    feature = "wifi-bcm43xx"
))]
pub mod net;
#[cfg(any(
    feature = "eth-stm32h7",
    feature = "eth-xmc4",
    feature = "eth-mcxn",
    feature = "eth-imx7",
    feature = "wifi-bcm43xx"
))]
pub use net::net_up;
#[cfg(feature = "wifi-bcm43xx")]
pub use net::net_up_wifi;
#[cfg(feature = "wifi-bcm43xx")]
pub use net::attach_wifi;
// The live state of each link, for the board's `/dev` entries: the
// links are the platform's, so what they are doing is its answer to
// give. See ADR 0003.
#[cfg(feature = "wifi-bcm43xx")]
pub use net::wlan_status;
#[cfg(any(
    feature = "eth-stm32h7",
    feature = "eth-xmc4",
    feature = "eth-mcxn",
    feature = "eth-imx7"
))]
pub use net::eth_status;

// ---- device tree (firmware-passed FDT) -------------------------------------

thyra_cmd::command!("peek", "peek <hexaddr> [words]: read memory (faults kill the shell)", |args| {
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

thyra_cmd::command!("poke", "poke <hexaddr> <hexval>: write one word (no seatbelt)", |args| {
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

thyra_cmd::command!("dt", "dt [ls|cat <path>]: the firmware-passed device tree", |args| {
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
    ls_header("");
    let mut children = node.children();
    while let Some(c) = children.next()? {
        ls_line(LsEntry::dir(c.name()));
    }
    let mut props = node.properties();
    while let Some(p) = props.next()? {
        ls_line(LsEntry { size: Some(p.data.len() as u64), ..LsEntry::file(p.name, "r--") });
    }
    // The driver's files, when one bound this node: what it is doing
    // and who holds it, beside the tree's facts about what it is. The
    // held files carry their holder and the tick the hold began.
    if let Some(d) = thyra_kernel::dev::by_node(path) {
        let holder = holder_name(d);
        for f in DriverFile::of(d) {
            let mut e = LsEntry::file(f.name(), "r--");
            if let Some(t) = f.since() {
                e.since = Some(t);
                e.owner = holder;
            }
            ls_line(e);
        }
    }
    Ok(())
}

/// What the tree calls the node at `path`: its `label`, else its
/// `compatible`.
fn node_label(path: &str) -> Option<&'static str> {
    let fdt = fdt()?;
    let node = fdt.find(path).ok()??;
    node.prop_str("label").ok().flatten().or_else(|| node.prop_str("compatible").ok().flatten())
}

/// Who holds `d`, as `ls` prints it in its owner column: the thread's
/// name, or the mount path of a mounted volume. Copied out, since the
/// mount table's names live behind its lock.
#[derive(Clone, Copy)]
struct Holder {
    buf: [u8; 32],
    len: usize,
}

impl Holder {
    fn of(s: &str) -> Self {
        let mut h = Holder { buf: [0; 32], len: 0 };
        let n = s.len().min(h.buf.len());
        h.buf[..n].copy_from_slice(&s.as_bytes()[..n]);
        h.len = n;
        h
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

fn holder_name(d: &'static thyra_kernel::dev::Device) -> Option<Holder> {
    if let Some(o) = thyra_kernel::dev::owner(d) {
        return Some(Holder::of(o.name));
    }
    let table = mounts();
    let (name, _) = table.mount_of(d)?;
    let mut h = Holder::of("");
    h.len = mounts::mount_path(name, &mut h.buf);
    Some(h)
}

/// One line of `ls`, in the long form: type and mode, owner, size,
/// the time its fact began, the name, then whatever the namespace
/// has to say about the entry. A column with nothing to say prints
/// `-`, never a made-up value.
struct LsEntry<'a> {
    kind: char,
    mode: &'a str,
    owner: Option<Holder>,
    size: Option<u64>,
    since: Option<u32>,
    name: &'a str,
    tail: &'a str,
}

impl<'a> LsEntry<'a> {
    fn dir(name: &'a str) -> Self {
        LsEntry { kind: 'd', mode: "rwx", owner: None, size: None, since: None, name, tail: "" }
    }
    fn file(name: &'a str, mode: &'a str) -> Self {
        LsEntry { kind: '-', mode, owner: None, size: None, since: None, name, tail: "" }
    }
}

/// The column names above a listing, in inverse video so they read
/// as a header and never as an entry. `tail` names the columns a
/// namespace appends after the name (`/dev`: the node and its label).
fn ls_header(tail: &str) {
    thyra_shell::table_header(format_args!(
        "  {:<4} {:<12} {:>12} {:<10} {:<10}  {}",
        "mode", "owner", "size", "since", "name", tail
    ));
}

/// One directory entry as a listing line. The same shape wherever a
/// volume is reached from, so `/mnt/sd0` and the root volume cannot
/// drift apart.
fn entry_line(e: &thyra_fs::Entry) -> LsEntry<'_> {
    if e.is_dir {
        LsEntry::dir(e.name())
    } else {
        LsEntry { size: Some(e.size as u64), ..LsEntry::file(e.name(), "rw-") }
    }
}

fn ls_line(e: LsEntry) {
    // Sizes right-aligned in twelve (a 16 GB card is eleven digits),
    // stamps left in ten (an hour of uptime), so the columns hold.
    struct Size(Option<u64>);
    impl core::fmt::Display for Size {
        fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
            match self.0 {
                Some(n) => write!(f, "{n:>12}"),
                None => write!(f, "{:>12}", "-"),
            }
        }
    }
    struct Stamp(Option<u32>);
    impl core::fmt::Display for Stamp {
        fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
            match self.0 {
                Some(t) => write!(f, "{:<10}", Since(t)),
                None => write!(f, "{:<10}", "-"),
            }
        }
    }
    // With a tail the name is a column too, so the tails line up.
    //
    // No trailing slash on a directory: the `d` in the mode column has
    // already said so, and a name printed with something that is not
    // part of it is a name you cannot copy back to the prompt. Tab
    // completion still appends one, where it saves typing a separator
    // rather than decorating a listing.
    if e.tail.is_empty() {
        kprintln!(
            "  {}{} {:<12} {} {} {}",
            e.kind,
            e.mode,
            e.owner.as_ref().map(Holder::as_str).unwrap_or("-"),
            Size(e.size),
            Stamp(e.since),
            e.name,
        );
    } else {
        kprintln!(
            "  {}{} {:<12} {} {} {:<10}  {}",
            e.kind,
            e.mode,
            e.owner.as_ref().map(Holder::as_str).unwrap_or("-"),
            Size(e.size),
            Stamp(e.since),
            e.name,
            e.tail
        );
    }
}

/// A kernel tick as a time since boot, the stamp on a file whose fact
/// began then: `+12.3s`.
struct Since(u32);

impl core::fmt::Display for Since {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let hz = thyra_kernel::timer::TICK_HZ as u32;
        let secs = self.0 / hz;
        let tenths = (self.0 % hz) * 10 / hz;
        // Rendered into a buffer first so a caller's width applies to
        // the whole stamp rather than to its last piece.
        let mut buf = [0u8; 24];
        let mut w = BufWriter { buf: &mut buf, len: 0 };
        use core::fmt::Write;
        let _ = if secs >= 3600 {
            write!(w, "+{}h{:02}m{:02}s", secs / 3600, (secs / 60) % 60, secs % 60)
        } else if secs >= 60 {
            write!(w, "+{}m{:02}.{tenths}s", secs / 60, secs % 60)
        } else {
            write!(w, "+{secs}.{tenths}s")
        };
        let len = w.len;
        f.pad(core::str::from_utf8(&buf[..len]).unwrap_or("?"))
    }
}

struct BufWriter<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl core::fmt::Write for BufWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let b = s.as_bytes();
        if self.len + b.len() > self.buf.len() {
            return Err(core::fmt::Error);
        }
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
        Ok(())
    }
}

/// One file a bound driver contributes under its tree node. Each is
/// one fact; a file exists only while its fact does (no owner, no
/// `owner` file), and a fact with a beginning carries its tick.
#[derive(Clone, Copy)]
enum DriverFile {
    /// The registry name of the driver that bound the node.
    Driver,
    /// The live reading, the driver's status hook.
    State,
    /// Who holds the device: the thread's name, or the mount path.
    Owner(u32),
    /// The holding thread's id, beside `owner` when the holder is one.
    Thread(u32),
    /// Capacity in 512-byte blocks, for a block device.
    Blocks,
    /// The erase block size, for a flash device.
    EraseBlock,
}

impl DriverFile {
    fn name(self) -> &'static str {
        match self {
            DriverFile::Driver => "driver",
            DriverFile::State => "state",
            DriverFile::Owner(_) => "owner",
            DriverFile::Thread(_) => "thread",
            DriverFile::Blocks => "blocks",
            DriverFile::EraseBlock => "erase-block",
        }
    }

    fn since(self) -> Option<u32> {
        match self {
            DriverFile::Owner(t) | DriverFile::Thread(t) => Some(t),
            _ => None,
        }
    }

    /// The files `d` has right now, in listing order.
    fn of(d: &'static thyra_kernel::dev::Device) -> impl Iterator<Item = DriverFile> {
        let mut files = [None; 6];
        let mut n = 0;
        let mut push = |f| {
            files[n] = Some(f);
            n += 1;
        };
        push(DriverFile::Driver);
        if d.status.is_some() {
            push(DriverFile::State);
        }
        if let Some(o) = thyra_kernel::dev::owner(d) {
            push(DriverFile::Owner(o.since));
            push(DriverFile::Thread(o.since));
        } else if let Some((_, since)) = mounts().mount_of(d) {
            push(DriverFile::Owner(since));
        }
        if d.block.is_some() {
            push(DriverFile::Blocks);
        }
        if d.flash.is_some() {
            push(DriverFile::EraseBlock);
        }
        files.into_iter().flatten()
    }

    fn by_name(d: &'static thyra_kernel::dev::Device, name: &str) -> Option<DriverFile> {
        DriverFile::of(d).find(|f| f.name() == name)
    }

    /// Print the file's content.
    fn cat(self, d: &'static thyra_kernel::dev::Device) {
        match self {
            DriverFile::Driver => kprintln!("{}", d.name),
            DriverFile::State => {
                if let Some(status) = d.status {
                    status();
                }
            }
            DriverFile::Owner(_) => match thyra_kernel::dev::owner(d) {
                Some(o) => kprintln!("{}", o.name),
                None => {
                    if let Some((name, _)) = mounts().mount_of(d) {
                        kprintln!("/mnt/{name}");
                    }
                }
            },
            DriverFile::Thread(_) => {
                if let Some(o) = thyra_kernel::dev::owner(d) {
                    kprintln!("{}", o.thread.index());
                }
            }
            DriverFile::Blocks => {
                if let Some(b) = d.block {
                    kprintln!("{}", b.blocks());
                }
            }
            DriverFile::EraseBlock => {
                if let Some(f) = d.flash {
                    kprintln!("{}", f.block_size());
                }
            }
        }
    }
}

fn dt_cat(fdt: &thyra_fdt::Fdt, path: &str) -> Result<(), thyra_fdt::FdtError> {
    if let Some(node) = fdt.find(path)? {
        let mut props = node.properties();
        while let Some(p) = props.next()? {
            kprint!("  {} = ", p.name);
            print_prop(p.data);
            kprintln!("");
        }
        // The driver's files after the wiring, each as `name = value`,
        // the state's lines under their own heading.
        if let Some(d) = thyra_kernel::dev::by_node(path) {
            for f in DriverFile::of(d) {
                match f {
                    DriverFile::State => {
                        kprintln!("  state:");
                        f.cat(d);
                    }
                    _ => {
                        kprint!("  {} = ", f.name());
                        f.cat(d);
                    }
                }
            }
        }
        return Ok(());
    }
    // Not a node; `ls` lists properties and a driver's files as
    // entries, so catting one must work too: try the last component
    // against the parent node.
    if let Some((parent, name)) = path.rsplit_once('/') {
        let parent = if parent.is_empty() { "/" } else { parent };
        if let Some(node) = fdt.find(parent)? {
            if let Some(data) = node.prop(name)? {
                kprint!("{name} = ");
                print_prop(data);
                kprintln!("");
                return Ok(());
            }
            if let Some((d, f)) = thyra_kernel::dev::by_node(parent).and_then(|d| DriverFile::by_name(d, name).map(|f| (d, f))) {
                f.cat(d);
                return Ok(());
            }
        }
    }
    Ok(kprintln!("dt: no node, property or driver file '{path}'"))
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
// hello is a SEPARATE crate (apps/hello), linked only against
// thyra-api, converted by xtask into the relocatable TAP2 format and
// embedded here so every target can prove the loader; the DISCO's
// mkfs additionally bakes it into the FAT volume so `run` can load it
// from disk, the full story.

// Generated by this crate's build script: the romdisk image, when the
// board's tree asked for one, and the (now empty) built-in file table.
include!(concat!(env!("OUT_DIR"), "/romdisk.rs"));

/// A read-only filesystem carried in the image, for a board with no
/// storage of its own.
///
/// The same littlefs every other volume uses, built by `cargo xtask`
/// and linked in, so there is one on-disk format in the system rather
/// than a second read-only one. It presents as a flash device because
/// that is what littlefs mounts; it simply refuses to be changed, and
/// the tree marks it read-only so nothing tries.
#[cfg(feature = "root-mount")]
struct RomDisk;

#[cfg(feature = "root-mount")]
impl thyra_kernel::dev::Flash for RomDisk {
    fn block_size(&self) -> u32 {
        512
    }
    fn block_count(&self) -> u32 {
        (ROMDISK.len() / 512) as u32
    }
    fn read(&self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), thyra_hal::BusError> {
        let start = (block as usize) * 512 + off as usize;
        let end = start + buf.len();
        match ROMDISK.get(start..end) {
            Some(src) => {
                buf.copy_from_slice(src);
                Ok(())
            }
            // A read past the end of the image: an out-of-range
            // request that completed with a bad result.
            None => Err(thyra_hal::BusError::Bus),
        }
    }
    // Write-protected, in the same sense a NOR with its pin tied is:
    // the device declines, and the filesystem reports that rather than
    // pretending the write happened.
    fn program(&self, _block: u32, _off: u32, _data: &[u8]) -> Result<(), thyra_hal::BusError> {
        Err(thyra_hal::BusError::Nack)
    }
    fn erase(&self, _block: u32) -> Result<(), thyra_hal::BusError> {
        Err(thyra_hal::BusError::Nack)
    }
}

#[cfg(feature = "root-mount")]
static ROMDISK_DEV: RomDisk = RomDisk;

/// What `cat /dev/romdisk` says: what it is and how much of it there is.
#[cfg(feature = "root-mount")]
fn romdisk_status() {
    kprintln!(
        "  {} KiB of littlefs, read-only, linked into this image",
        ROMDISK.len() / 1024
    );
    kprintln!("  built by `cargo xtask build`; a board with storage uses that instead");
}

#[cfg(feature = "root-mount")]
static ROMDISK_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
    name: "romdisk",
    class: thyra_kernel::dev::Class::Block,
    info: "read-only programs carried in the image",
    node: board_current::ROMDISK_NODE,
    block: None,
    flash: Some(&ROMDISK_DEV),
    reserved: 0,
    status: Some(romdisk_status),
};

/// Register the romdisk, if this image carries one.
///
/// Under the same feature as the root mount: a read-only volume with
/// nothing to mount it is a device nobody can reach.
#[cfg(not(feature = "root-mount"))]
fn register_romdisk() {}

#[cfg(feature = "root-mount")]
fn register_romdisk() {
    if ROMDISK.is_empty() {
        return;
    }
    if !thyra_kernel::dev::register(&ROMDISK_DEVICE) {
        kprintln!("romdisk: no slot in the device registry");
    }
}



/// The command fallback: an unrecognized word is looked up on the
/// mounted volumes and, if it is a TAP2 app image, executed: programs on
/// disk ARE commands. Foreground by default (the app owns the console
/// until it exits); a trailing `&` backgrounds it. Paths resolve
/// against the working directory, so `cd /mnt/emmc0` then `top` works.
/// Where a bare word is looked for.
///
/// One directory. A board with storage is given its programs by the
/// host; a board with none carries them on the read-only volume its
/// tree declares, and mounts that at `/`. Either way they are files on
/// a volume under this name, so there is one place to look and no
/// question of precedence.
///
/// The working directory is NOT on it, and that was learned the hard
/// way. It used to be searched first, on the reasoning that a program
/// you just built beside you should win. What happened instead: a
/// months-old copy of `hello` left at the root of a volume shadowed
/// both the installed one and the image's, and typing `hello` there
/// ran the stale binary with no indication that it had. This is why
/// Unix keeps `.` off the path. A file beside you runs as `./name`,
/// where saying so is the point.
const BIN: &str = "/bin";

/// `/bin/<word>`, written into `out`. `None` if it would not fit.
fn bin_path<'a>(word: &str, out: &'a mut [u8; PATH_MAX]) -> Option<&'a str> {
    join(&[BIN, "/", word], out)
}

fn join<'a>(parts: &[&str], out: &'a mut [u8; PATH_MAX]) -> Option<&'a str> {
    let mut n = 0;
    for part in parts.iter().copied() {
        let b = part.as_bytes();
        if n + b.len() > out.len() {
            return None;
        }
        out[n..n + b.len()].copy_from_slice(b);
        n += b.len();
    }
    core::str::from_utf8(&out[..n]).ok()
}

/// Every program a bare word could name, `/bin` first because it wins.
///
/// A name in `/bin` shadows the image's program of the same name, so
/// the image's is not listed: what `help` shows and what would run
/// have to be the same thing, or the listing is a trap.
fn list_programs(emit: &mut dyn FnMut(&str, &str)) {
    let readable = with_volume(BIN, |vol, inner| {
        vol.list(inner, |e| {
            if !e.is_dir {
                emit(e.name(), BIN);
            }
        })
    });
    // Three different situations, and only one of them is a fault.
    // No `/bin` at all is what a board looks like before anything has
    // been put on it, and saying how to fix that is more use than
    // reporting it as an error. A volume that will not answer is the
    // fault.
    #[cfg(feature = "root-mount")]
    if board_current::ROOT_NODE.is_some() {
        match readable {
            Ok(Ok(())) => {}
            Ok(Err(thyra_fs::FsError::NotFound)) => {
                kprintln!("  (no {BIN} yet: `cargo xtask apps <board>` puts programs there)")
            }
            Ok(Err(e)) => kprintln!("  ({BIN}: {})", copy_err(e)),
            Err(msg) => kprintln!("  ({BIN}: {msg})"),
        }
    }
    let _ = readable;
}

/// Why a bare word could not have come from `/bin`, when the answer is
/// something other than "there is no such program".
///
/// This is the message a freshly flashed board needs. With a root
/// declared but not yet formatted, `ps`, `kill`, `echo` and `uptime`
/// are all missing at once, because they are programs now and there is
/// nowhere for them to be; "unknown command 'ps'" on its own would send
/// someone looking for the wrong fault.
///
/// It costs a directory read, which on a NOR takes a moment. That is
/// the error path only, and it is paid once per mistyped word.
#[cfg(feature = "root-mount")]
fn path_status() -> Option<&'static str> {
    if board_current::ROOT_NODE.is_none() {
        return None;
    }
    match with_volume(BIN, |vol, inner| vol.list(inner, |_| {})) {
        Ok(Ok(())) => None,
        Ok(Err(thyra_fs::FsError::NotFound)) => {
            Some("no /bin yet: `cargo xtask apps <board>` from the host puts the programs there")
        }
        Ok(Err(_)) => Some("/bin will not read; `ls /bin` says why"),
        // No volume at all: the root was declared and did not mount,
        // which the boot line above already reported.
        Err(_) => Some("no root mounted, so no /bin: `mkfs` it, reboot, then `cargo xtask apps`"),
    }
}

fn exec_fallback(line: &str) -> bool {
    let line = line.trim();
    let (word, background) = match line.strip_suffix('&') {
        Some(p) => (p.trim_end(), true),
        None => (line, false),
    };
    // The first word names the program; the rest is its argument
    // string, handed over whole rather than split into an argv. A
    // program that wants words splits them itself, and the ABI stays
    // one pull instead of an array of pointers into the loader's span.
    let (word, args) = match word.split_once(' ') {
        Some((w, rest)) => (w, rest.trim()),
        None => (word, ""),
    };
    if word.is_empty() {
        return false;
    }
    // A word with a '/' in it is an explicit path: it is itself, it is
    // not searched for, and its errors are reported rather than
    // becoming "unknown command".
    let explicit = word.contains('/');
    let Some(resolved) = resolve(word) else { return false };
    let path = resolved.as_str();
    // A bare word is looked for on the path, and nowhere else. An
    // explicit path, which is anything containing a '/', is itself and
    // is not searched for: `./name` runs the file beside you.
    let mut binbuf = [0u8; PATH_MAX];
    let path = if explicit {
        path
    } else if let Some(p) = bin_path(word, &mut binbuf) {
        // Not probed first. Opening a file on this board's flash costs
        // more than a hundred milliseconds, and asking whether it is
        // there before reading it paid that twice for every program
        // run. The loader reports a missing file perfectly well, and
        // `explicit` decides whether that is worth printing.
        p
    } else {
        // Not on the path: an unknown word, which the shell reports
        // better than this can.
        return false;
    };

    // On a volume, or nowhere. This subsumes the check that used to
    // ask whether the working directory looked like `/mnt/...`: a bare
    // word resolves through the cwd, so if the result is on a volume
    // then the cwd was too, and if the cwd is stale or is `/dev` the
    // resolved path is not on a volume and never reaches a loader.
    // The old spelling also refused a program sitting on the root
    // volume, which is where programs are going to live.
    if mounts::split(path).is_none() {
        return false;
    }
    let name_full = path.rsplit('/').next().unwrap_or("app");
    let name = name_full.split('.').next().unwrap_or(name_full);
    run_image(word, name, args, explicit, background, |ld| {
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
            (Err(msg), _) => Err(FeedError::Volume(msg)),
            (Ok(Err(e)), _) => Err(FeedError::Fs(e)),
            (_, Some(e)) => Err(FeedError::Load(e)),
            (Ok(Ok(_)), None) => Ok(()),
        }
    })
}

/// Why an image could not be fed to the loader. Where the bytes came
/// from decides whether the user hears about it: a missing file is
/// only news when the path was explicit, a broken image always is.
enum FeedError {
    Volume(&'static str),
    Fs(thyra_fs::FsError),
    Load(thyra_kernel::loader::LoadError),
}

/// Feed an image to a fresh loader and run it as `name`: in the
/// foreground (the app owns the console until it exits) unless it is
/// a daemon or `background` asked for `&`. Returns whether the word
/// was handled, so the shell knows when to say "unknown command".
fn run_image(
    word: &str,
    name: &str,
    args: &str,
    explicit: bool,
    background: bool,
    feed: impl FnOnce(&mut thyra_kernel::loader::Loader) -> Result<(), FeedError>,
) -> bool {
    let mut ld = thyra_kernel::loader::Loader::new();
    match feed(&mut ld) {
        Err(FeedError::Volume(msg)) => {
            if explicit {
                kprintln!("{word}: {msg}");
            }
            return explicit;
        }
        Err(FeedError::Fs(e)) => {
            if explicit {
                kprintln!("{word}: {e:?}");
            }
            return explicit;
        }
        Err(FeedError::Load(e)) => {
            use thyra_kernel::loader::LoadError;
            match e {
                LoadError::TooBig { needed, available } => kprintln!(
                    "{word}: too big for the app arena: needs {}, {} free",
                    fmt_size(needed as u64),
                    fmt_size(available as u64)
                ),
                other => kprintln!("{word}: not runnable ({other:?})"),
            }
            return true;
        }
        Ok(()) => {}
    }
    // Daemons (self-declared in the header) never hold the console;
    // interactive apps do, unless '&' backgrounds.
    let daemon = ld.is_daemon();
    match ld.finish_with_args(name, 2, args) {
        Ok(tid) => {
            if daemon || background {
                // Let the app's start-up output land first, so the
                // prompt returns AFTER it instead of being buried under it.
                sched::sleep_ms(200);
                kprintln!("{name}: running in the background, thread {}", tid.index());
            } else {
                sched::join(tid);
                // The status has to be read before the span is reaped,
                // which is where it lives. Nothing is printed for zero:
                // a program that worked should be silent about it.
                let status = thyra_kernel::loader::status_of(tid);
                thyra_kernel::loader::reap();
                if let Some(code) = status.filter(|&c| c != 0) {
                    kprintln!("{name}: exit {code}");
                }
            }
            true
        }
        Err(e) => {
            kprintln!("{word}: load failed ({e:?})");
            true
        }
    }
}

// ---- the path tree: /dev, /sys, /mnt ---------------------------------------
//
// One namespace over the three layers: /dev is the device registry
// (what came up), /sys the device model (the tree, firmware-passed
// or embedded, same view), /mnt the mounted volumes. `ls`, `cat` and
// `fsum` dispatch on the first path component; boards contribute by
// registering devices, nothing here names a driver.

// The mount table itself lives in [`mounts`]; `with_volume` is its
// one-path convenience, re-exported at the crate root.

fn fdt() -> Option<thyra_fdt::Fdt<'static>> {
    // SAFETY: the address came from the boot register or the embedded
    // blob; from_addr validates the header before trusting any of it.
    thyra_kernel::dtb_addr().and_then(|a| unsafe { thyra_fdt::Fdt::from_addr(a) }.ok())
}

// ---- the working directory --------------------------------------------------

/// The longest path anything in the namespace stores.
///
/// One constant, because the shell's working directory and the
/// application ABI's per-handle path now describe the same namespace:
/// they disagreed at 96 and 128 while every path began `/mnt/`, and a
/// root volume makes the difference reachable.
pub const PATH_MAX: usize = 128;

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
        "/" | "/dev" | "/sys" | "/mnt" => Ok(()),
        p if p.starts_with("/dev/") => Err("not a directory"),
        p if p.starts_with("/sys/") => {
            let fdt = fdt().ok_or("no device tree on this kernel")?;
            match fdt.find(&p["/sys".len()..]) {
                Ok(Some(_)) => Ok(()),
                Ok(None) => Err("no such node"),
                Err(_) => Err("malformed tree"),
            }
        }
        // Anything else is a volume's, if a volume holds it: under
        // `/mnt/<name>`, or on the root volume when one is mounted.
        // `Mounts` decides which, and says so when neither.
        p => match with_volume(p, |vol, inner| vol.list(inner, |_| ())) {
            Err(msg) => Err(msg),
            Ok(Err(thyra_fs::FsError::NotADirectory)) => Err("not a directory"),
            Ok(Err(thyra_fs::FsError::NotFound)) => Err("no such directory"),
            Ok(Err(_)) => Err("volume error"),
            Ok(Ok(())) => Ok(()),
        },
    }
}

thyra_cmd::command!("cd", "cd [path]: change directory (.. and relative paths work)", |args| {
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

thyra_cmd::command!("pwd", "print the working directory", |_| {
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
        // Devices by name, or by their `/dev/` path, whichever the
        // user started typing; the commands take either.
        "mount" | "mkfs" => thyra_kernel::dev::for_each(|d| {
            if let Some(rest) = word.strip_prefix("/dev/") {
                if d.name.starts_with(rest) {
                    let mut buf = [0u8; 64];
                    let n = 5 + d.name.len();
                    if n <= buf.len() {
                        buf[..5].copy_from_slice(b"/dev/");
                        buf[5..n].copy_from_slice(d.name.as_bytes());
                        if let Ok(s) = core::str::from_utf8(&buf[..n]) {
                            emit(s);
                        }
                    }
                }
            } else if d.name.starts_with(word) {
                emit(d.name);
            }
        }),
        "umount" => {
            for name in mounts().names() {
                if name.starts_with(word) {
                    emit(name);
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
            push("sys", true);
            push("mnt", true);
            // And what the root volume holds, so `/et<TAB>` completes
            // to `/etc/` on a board that has one.
            let _ = with_volume("/", |vol, inner| {
                let _ = vol.list(inner, |e| push(e.name(), e.is_dir));
            });
        }
        "/dev" => thyra_kernel::dev::for_each(|d| push(d.name, false)),
        "/mnt" => {
            for name in mounts().names().filter(|n| *n != mounts::ROOT) {
                push(name, true);
            }
        }
        p if p == "/sys" || p.starts_with("/sys/") => {
            let Some(fdt) = fdt() else { return };
            let node_path = &p["/sys".len()..];
            let node_path = if node_path.is_empty() { "/" } else { node_path };
            let Ok(Some(node)) = fdt.find(node_path) else { return };
            let mut children = node.children();
            while let Ok(Some(c)) = children.next() {
                push(c.name(), true);
            }
            if cmd == "cat" {
                // Properties and a driver's files are cattable, so they
                // complete there too.
                let mut props = node.properties();
                while let Ok(Some(pr)) = props.next() {
                    push(pr.name, false);
                }
                if let Some(d) = thyra_kernel::dev::by_node(node_path) {
                    for f in DriverFile::of(d) {
                        push(f.name(), false);
                    }
                }
            }
        }
        p => {
            let _ = with_volume(p, |vol, inner| {
                let _ = vol.list(inner, |e| push(e.name(), e.is_dir));
            });
        }
    }
}

/// Mount the board's root filesystem, once, before the first prompt is
/// likely to be typed into.
///
/// A task rather than part of boot: littlefs's mount walks the whole
/// tree to rebuild its free-block map, and a board should reach a
/// prompt whether or not its flash answers. If this fails the shell is
/// still there, `/` is still the four reserved names, and the reason
/// is on the console rather than in a hang.
///
/// From here on the root device is one nothing may quietly destroy:
/// `mkfs` and a board's own bench commands ask the mount table before
/// they erase, which until now was a guard over a mount nobody had
/// made.
#[cfg(feature = "root-mount")]
fn mount_root() {
    use board_current as board;
    // A board that declares no root simply has none: `/` is the four
    // reserved names, which is what every board had before this.
    let Some(node) = board::ROOT_NODE else { return };
    let Some(dev) = thyra_kernel::dev::by_node(node) else {
        // The tree named a node and no driver bound it. Worth saying:
        // it means the board's own registration is missing or failed,
        // not that the flash is empty.
        return kprintln!("root: the tree names {node}, but no device registered it");
    };
    let mut table = mounts();
    match table.mount(dev, mounts::At::Root) {
        Ok(vol) => {
            let kind = vol.kind().as_str();
            let cluster = fmt_size(vol.cluster_bytes() as u64);
            kprintln!("root: {} mounted at / ({kind}, {cluster} clusters)", dev.name);
        }
        Err(mounts::MountError::Fs(thyra_fs::FsError::NoFilesystem)) => {
            kprintln!("root: {} has no filesystem (`mkfs {} yes`, then reboot)", dev.name, dev.name)
        }
        Err(e) => kprintln!("root: {} would not mount ({e:?}); / has no volume", dev.name),
    }
}

/// Install the completer on whichever core this image runs, so the
/// M4's remote shell completes too.
#[task(name = "tabcomp", prio = 1, stack = 2048, on = cores(0, 1))]
fn tabcomp(_: usize) {
    thyra_shell::set_completer(path_complete);
    thyra_shell::set_command_fallback(exec_fallback);
    // Let anything holding a `&Device` ask whether a filesystem is
    // live on it, including a board's own commands, which cannot see
    // this crate.
    thyra_kernel::dev::set_storage_lookup(mounts::storage_lookup);
    // What `help` lists and what a first-word Tab offers: the search
    // path is this crate's, so the shell asks rather than assuming.
    thyra_shell::set_program_lister(list_programs);
    // So "unknown command 'ps'" on a board with no root says which of
    // the two things went wrong.
    #[cfg(feature = "root-mount")]
    thyra_shell::set_path_status(path_status);
    // Before the root mount looks for its device: on a board with no
    // storage the romdisk IS that device.
    register_romdisk();
    // Install this image's filesystem behind the application ABI, so a
    // loaded app can open/read/write files (ADR 0002).
    crate::fsabi::install();
    // The board's root, mounted on the shell's stack rather than a
    // task of its own. A littlefs mount peaks at 7,716 bytes in a
    // debug build, MEASURED here, which is more than the tightest
    // image on this board has spare; the shell already carries 24 KiB
    // for exactly this class of deep generic code and is asleep until
    // someone types. This task is higher priority than the shell, so
    // the hook is in place before it wakes.
    //
    // An image running the ABI-only shell instead mounts what it wants
    // itself and has no root; it is a demonstration, not a board's
    // usual init.
    #[cfg(feature = "root-mount")]
    thyra_shell::set_boot_hook(mount_root);
}

thyra_cmd::command!("mount", "mount [dev]: mount a storage device under /mnt", |args| {
    use thyra_kernel::dev;
    // Bare `mount` takes the first storage device that mounts, not
    // the first one registered: a board can carry an empty NOR socket
    // or an empty card slot ahead of the medium that is actually
    // there, and "Corrupt" from a socket with nothing in it is not an
    // answer.
    let name = args.trim();
    if name.is_empty() {
        let mut tried = 0;
        for dev in dev::all().filter(|d| d.class == dev::Class::Block) {
            tried += 1;
            if mount_one(dev, true) {
                return;
            }
        }
        return kprintln!(
            "{}",
            if tried == 0 { "no storage device (see `ls /dev`)" } else { "nothing mounted: name one (`mount <dev>`) to see why" }
        );
    }
    let name = name.strip_prefix("/dev/").unwrap_or(name);
    let Some(dev) = dev::by_name(name) else {
        return kprintln!("no such storage device (see `ls /dev`)");
    };
    mount_one(dev, false);
});

/// Mount `dev` and report; `quiet` skips the failure lines, for the
/// bare `mount` that walks the devices. True on success.
fn mount_one(dev: &'static thyra_kernel::dev::Device, quiet: bool) -> bool {
    use mounts::MountError;
    let mut table = mounts();
    let r = table.mount(dev, mounts::At::Mnt);
    if quiet && r.is_err() {
        return false;
    }
    match r {
        Err(MountError::NotABlockDevice) => kprintln!("{}: not a storage device", dev.name),
        Err(MountError::AlreadyMounted) => {
            kprintln!("{} is already mounted (see `df`)", dev.name)
        }
        Err(MountError::TableFull) => kprintln!("mount table full"),
        Err(MountError::NameTooLong) => kprintln!("mount {}: name too long", dev.name),
        Err(MountError::NameReserved) => {
            kprintln!("mount {}: `{}` is the root volume's name", dev.name, mounts::ROOT)
        }
        // An absent card answers nothing, which reaches us as a bus
        // timeout; say so plainly instead of printing the raw error.
        Err(MountError::Fs(thyra_fs::FsError::Io(thyra_hal::BusError::Timeout))) => {
            kprintln!("mount {}: no card, or the device is not answering", dev.name)
        }
        Err(MountError::Fs(thyra_fs::FsError::NoFilesystem)) => {
            kprintln!("mount {}: no filesystem here (`mkfs {} yes` to format)", dev.name, dev.name)
        }
        Err(MountError::Fs(e)) => kprintln!("mount {}: {e:?}", dev.name),
        Ok(vol) => {
            let kind = vol.kind().as_str();
            let label = vol.label();
            let cluster = fmt_size(vol.cluster_bytes() as u64);
            let mut buf = [0u8; 32];
            let n = mounts::mount_path(dev.name, &mut buf);
            kprintln!(
                "mounted {} '{}' at {} ({} clusters)",
                kind,
                label,
                core::str::from_utf8(&buf[..n]).unwrap_or("?"),
                cluster
            );
            return true;
        }
    }
    false
}

thyra_cmd::command!("umount", "umount <name>: unmount a volume by its name", |args| {
    let name = args.trim();
    let name = name.strip_prefix("/mnt/").unwrap_or(name).trim_end_matches('/');
    if mounts().unmount(name) {
        kprintln!("unmounted /mnt/{name}");
    } else {
        kprintln!("no such mount");
    }
});

thyra_cmd::command!("mkfs", "mkfs <dev> yes [littlefs|fat16|fat32|exfat]: format <dev> empty (DESTROYS it)", |args| {
    // The target is always named: a board with an SD slot AND a NOR
    // flash must never guess which one dies. Write policy stays with
    // the device: a read-only registration refuses the first block and
    // mkfs reports it. Without a kind, the device decides: littlefs on
    // a flash device, else the FAT family by size.
    let mut words = args.split_whitespace();
    let (Some(name), confirm) = (words.next(), words.next()) else {
        return kprintln!("usage: mkfs <dev> yes [littlefs|fat16|fat32|exfat] (see `ls /dev`)");
    };
    let kind = match words.next() {
        None => None,
        Some("littlefs") => Some(thyra_fs::Kind::LittleFs),
        Some("fat16") => Some(thyra_fs::Kind::Fat16),
        Some("fat32") => Some(thyra_fs::Kind::Fat32),
        Some("exfat") => Some(thyra_fs::Kind::ExFat),
        Some(other) => return kprintln!("mkfs: unknown kind '{other}' (littlefs, fat16, fat32 or exfat)"),
    };
    let name = name.strip_prefix("/dev/").unwrap_or(name);
    let Some(dev) = thyra_kernel::dev::by_name(name) else {
        return kprintln!("no such device '{name}' (see `ls /dev`)");
    };
    if dev.block.is_none() && dev.flash.is_none() {
        return kprintln!("{}: not a storage device", dev.name);
    }
    if confirm != Some("yes") {
        return kprintln!("this overwrites {} entirely. `mkfs {} yes` if you mean it", dev.name, dev.name);
    }
    let littlefs = match kind {
        None => dev.flash.is_some(),
        Some(thyra_fs::Kind::LittleFs) => true,
        Some(_) => false,
    };
    // Refuse the device that is mounted, rather than unmounting every
    // device that is. The blunt version was safe while a mount was
    // always something a human had just asked for; it stops being safe
    // once a board mounts a root at boot, because formatting an SD card
    // would take the running system's filesystem down with it.
    let mut where_buf = [0u8; thyra_kernel::dev::MOUNT_PATH_MAX];
    if let Some(at) = thyra_kernel::dev::mounted_at(dev, &mut where_buf) {
        return kprintln!("mkfs {}: mounted at {at}. `umount {}` first", dev.name, dev.name);
    }
    if littlefs {
        let Some(flash) = dev.flash else {
            return kprintln!("mkfs {}: littlefs needs a flash device (this one has no erase blocks)", dev.name);
        };
        let Some(bufs) = mounts::format_buffers() else {
            return kprintln!("mkfs {}: every mount slot is in use; `umount` something first", dev.name);
        };
        return match thyra_lfs::mkfs::mkfs(mounts::RegistryFlash(flash), bufs) {
            Err(e) => kprintln!("mkfs {}: failed ({e:?})", dev.name),
            Ok(v) => kprintln!(
                "empty littlefs volume on {} ({} blocks of {}); `mount {}` to use it",
                dev.name,
                v.block_count(),
                fmt_size(v.block_size() as u64),
                dev.name
            ),
        };
    }
    let Some(ops) = dev.block else {
        return kprintln!("mkfs {}: no block view of this device for a FAT format", dev.name);
    };
    let blocks = ops.blocks();
    if blocks == 0 {
        return kprintln!("mkfs {}: device will not state its size", dev.name);
    }
    let mut disk = RegistryDisk(ops);
    // A device may carry a bootloader in front of the first partition
    // (the pico's eMMC holds U-Boot); the format starts after it.
    let r = thyra_fs::mkfs::mkfs_with(&mut disk, blocks, kind, dev.reserved);
    match r {
        Err(e) => kprintln!("mkfs {}: failed ({e:?})", dev.name),
        Ok(kind) => kprintln!(
            "empty {} volume on {} ({} blocks); `mount {}` to use it",
            kind.as_str(),
            dev.name,
            blocks,
            dev.name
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

thyra_cmd::command!("df", "df: free space on every mounted volume", |_| {
    let (mut n, mut tsize, mut tused) = (0u32, 0u64, 0u64);
    thyra_shell::table_header(format_args!("{:<10} {:>6} {:>6} {:>6} {:>4}  {:<12}", "volume", "size", "used", "avail", "use%", "mounted on"));
    mounts().for_each(|name, vol| {
        let cb = vol.cluster_bytes() as u64;
        let total = vol.total_data_clusters() as u64 * cb;
        let free = match vol.free_clusters() {
            Ok(f) => f as u64 * cb,
            Err(err) => return kprintln!("df: {name}: {err:?}"),
        };
        let used = total - free;
        let pct = if total > 0 { used * 100 / total } else { 0 };
        let mut at = [0u8; 32];
        let at_len = mounts::mount_path(name, &mut at);
        kprintln!(
            "{:<10} {:>6} {:>6} {:>6} {:>3}%  {}",
            name,
            fmt_size(total),
            fmt_size(used),
            fmt_size(free),
            pct,
            core::str::from_utf8(&at[..at_len]).unwrap_or("?"),
        );
        n += 1;
        tsize += total;
        tused += used;
    });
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

/// Copy `src` to `dst` under
/// `/mnt`. A `dst` naming an existing directory receives the file
/// under its source name, like Unix cp. With `recursive`, a directory
/// source is mirrored whole.
fn do_cp(src: &str, dst: &str, recursive: bool) -> Result<tree::Count, &'static str> {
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
    let (dname, dinner) = mounts::split(dst).ok_or("destination is not on a mounted volume")?;

    let (sname, sinner) = mounts::split(src).ok_or("source is not on a mounted volume")?;
    if sname == dname {
        if sinner.eq_ignore_ascii_case(dinner) {
            return Err("source and destination are the same file");
        }
        // Mirroring a tree into its own subtree would copy what it just
        // wrote, for ever.
        if recursive && inside(sinner, dinner) {
            return Err("destination is inside the source");
        }
        if recursive {
            return mounts().with(src, |vol, _| {
                tree::copy_tree(&mut tree::Tree::Same(vol), sinner, dinner).map_err(copy_err)
            })?;
        }
        let bytes = mounts().with(src, |vol, _| vol.copy(sinner, dinner).map_err(copy_err))??;
        return Ok(tree::Count { files: 1, dirs: 0, bytes });
    }
    if recursive {
        return mounts().with_two(src, dst, |s, si, d, di| {
            tree::copy_tree(&mut tree::Tree::Cross { src: s, dst: d }, si, di).map_err(copy_err)
        })?;
    }
    let bytes =
        mounts().with_two(src, dst, |s, si, d, di| d.copy_from(s, si, di).map_err(copy_err))??;
    Ok(tree::Count { files: 1, dirs: 0, bytes })
}

/// Whether `inner` sits below `outer`, both being paths inside one
/// volume. An empty `outer` is that volume's root, which contains
/// everything.
fn inside(outer: &str, inner: &str) -> bool {
    if outer.is_empty() {
        return !inner.is_empty();
    }
    inner.len() > outer.len()
        && inner.as_bytes()[outer.len()] == b'/'
        && inner[..outer.len()].eq_ignore_ascii_case(outer)
}

/// Strip a leading `-r` (or `-R`) from a command's arguments.
fn recursive_flag(args: &str) -> (bool, &str) {
    let a = args.trim();
    for f in ["-r", "-R"] {
        if let Some(rest) = a.strip_prefix(f) {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                return (true, rest.trim());
            }
        }
    }
    (false, a)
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
        // These carry a written reason: "already exists", "path too
        // long", a format the driver will not touch. Say it.
        thyra_fs::FsError::Unsupported(m) => m,
        _ => "filesystem error",
    }
}

thyra_cmd::command!("cp", "cp [-r] <src> <dst>: copy a file, or a tree with -r", |args| {
    let (recursive, rest) = recursive_flag(args);
    let mut w = rest.split_whitespace();
    let (Some(s), Some(d), None) = (w.next(), w.next(), w.next()) else {
        return kprintln!("usage: cp [-r] <src> <dst>");
    };
    let (Some(src), Some(dst)) = (resolve(s), resolve(d)) else {
        return kprintln!("cp: path too long");
    };
    match do_cp(src.as_str(), dst.as_str(), recursive) {
        Err(e) => kprintln!("cp: {e}"),
        Ok(n) if n.dirs == 0 => kprintln!("{} bytes copied", n.bytes),
        Ok(n) => kprintln!(
            "{} file{}, {} director{}, {} bytes copied",
            n.files,
            if n.files == 1 { "" } else { "s" },
            n.dirs,
            if n.dirs == 1 { "y" } else { "ies" },
            n.bytes,
        ),
    }
});

thyra_cmd::command!("mv", "mv [-r] <src> <dst>: move or rename; -r moves a tree", |args| {
    let (recursive, rest) = recursive_flag(args);
    let mut w = rest.split_whitespace();
    let (Some(s), Some(d), None) = (w.next(), w.next(), w.next()) else {
        return kprintln!("usage: mv [-r] <src> <dst>");
    };
    let (Some(src), Some(dst)) = (resolve(s), resolve(d)) else {
        return kprintln!("mv: path too long");
    };
    let (src, dst) = (src.as_str(), dst.as_str());
    let (Some((sname, _)), Some((dname, din))) =
        (mounts::split(src), mounts::split(dst))
    else {
        return kprintln!("mv: both paths must be on a mounted volume");
    };
    if sname == dname {
        // Same volume: a rename moves no data. Only a directory needs
        // more, because no filesystem here renames one.
        match with_volume(src, |vol, sin| vol.rename(sin, din)) {
            Err(msg) => return kprintln!("mv: {msg}"),
            Ok(Ok(())) => return,
            Ok(Err(thyra_fs::FsError::IsADirectory)) if !recursive => {
                return kprintln!("mv: is a directory (try -r)")
            }
            Ok(Err(thyra_fs::FsError::IsADirectory)) => {}
            Ok(Err(e)) => return kprintln!("mv: {}", copy_err(e)),
        }
    }
    // Either volumes differ, or it is a directory this filesystem will
    // not rename: copy it across and drop the original.
    let moved = match do_cp(src, dst, recursive) {
        Err(e) => return kprintln!("mv: {e}"),
        Ok(n) => n,
    };
    let gone = if recursive {
        with_volume(src, |vol, inner| tree::remove_tree(vol, inner).map(|_| ()))
    } else {
        with_volume(src, |vol, inner| vol.remove(inner))
    };
    match gone {
        Err(msg) => kprintln!("mv: copied, but: {msg}"),
        Ok(Err(e)) => kprintln!("mv: copied, but: {}", copy_err(e)),
        Ok(Ok(())) if moved.dirs > 0 => kprintln!(
            "{} file{}, {} director{} moved",
            moved.files,
            if moved.files == 1 { "" } else { "s" },
            moved.dirs,
            if moved.dirs == 1 { "y" } else { "ies" },
        ),
        Ok(Ok(())) => {}
    }
});

thyra_cmd::command!("rm", "rm [-r] <path>: delete a file, or a tree with -r", |args| {
    let (recursive, rest) = recursive_flag(args);
    let Some(p) = resolve(rest) else {
        return kprintln!("rm: path too long");
    };
    let p = p.as_str();
    if recursive {
        // A volume root is not a directory anyone can remove, and
        // emptying one wholesale is what `mkfs` is for.
        if mounts::split(p).is_some_and(|(_, inner)| inner.is_empty()) {
            return kprintln!("rm: refusing to empty a whole volume (use mkfs)");
        }
        return match with_volume(p, |vol, inner| tree::remove_tree(vol, inner)) {
            Err(msg) => kprintln!("rm: {msg}"),
            Ok(Err(e)) => kprintln!("rm: {}", copy_err(e)),
            Ok(Ok(n)) => kprintln!(
                "{} file{}, {} director{} removed",
                n.files,
                if n.files == 1 { "" } else { "s" },
                n.dirs,
                if n.dirs == 1 { "y" } else { "ies" },
            ),
        };
    }
    match with_volume(p, |vol, inner| vol.remove(inner)) {
        Err(msg) => kprintln!("rm: {msg}"),
        Ok(Err(thyra_fs::FsError::IsADirectory)) => {
            kprintln!("rm: is a directory (try rmdir, or rm -r)")
        }
        Ok(Err(e)) => kprintln!("rm: {}", copy_err(e)),
        Ok(Ok(())) => {}
    }
});

thyra_cmd::command!("mkdir", "mkdir <dir>: create a directory", |args| {
    let Some(p) = resolve(args.trim()) else {
        return kprintln!("mkdir: path too long");
    };
    match with_volume(p.as_str(), |vol, inner| vol.mkdir(inner)) {
        Err(msg) => kprintln!("mkdir: {msg}"),
        Ok(Err(e)) => kprintln!("mkdir: {}", copy_err(e)),
        Ok(Ok(())) => {}
    }
});

thyra_cmd::command!("rmdir", "rmdir <dir>: remove an empty directory", |args| {
    let Some(p) = resolve(args.trim()) else {
        return kprintln!("rmdir: path too long");
    };
    match with_volume(p.as_str(), |vol, inner| vol.rmdir(inner)) {
        Err(msg) => kprintln!("rmdir: {msg}"),
        Ok(Err(e)) => kprintln!("rmdir: {}", copy_err(e)),
        Ok(Ok(())) => {}
    }
});

thyra_cmd::command!("ls", "ls [path]: list /dev, /sys, /mnt and files", |args| {
    let Some(resolved) = resolve(args.trim()) else {
        return kprintln!("ls: path too long");
    };
    let path = resolved.as_str();
    match path.trim_end_matches('/') {
        "" => {
            ls_header("");
            // The four reserved names first. They are not files: no
            // size, no time, and nothing on the root volume can shadow
            // them, which is why they can be printed without asking it.
            for name in ["dev", "sys", "mnt"] {
                ls_line(LsEntry::dir(name));
            }
            // Then the root volume's own entries, when a board has one.
            // No error if it has none: `/` is a real place either way,
            // and on a board without storage it is exactly these four.
            let _ = with_volume("/", |vol, inner| {
                vol.list(inner, |e| ls_line(entry_line(e)))
            });
        }
        "/dev" => {
            // A device line: `b` for block storage, `c` for the rest,
            // its holder, its size in bytes when it is storage, when
            // the hold began, the name, then the node and the sentence.
            let mut n = 0;
            ls_header("node               label");
            let devs: [Option<&'static thyra_kernel::dev::Device>; 24] = {
                let mut a = [None; 24];
                let mut i = 0;
                thyra_kernel::dev::for_each(|d| {
                    if i < a.len() {
                        a[i] = Some(d);
                        i += 1;
                    }
                });
                a
            };
            for d in devs.into_iter().flatten() {
                n += 1;
                let (kind, mode) = if d.block.is_some() || d.flash.is_some() { ('b', "rw-") } else { ('c', "rw-") };
                // A block device that cannot say its size (nothing on the
                // header, no card) shows none rather than zero.
                let size = d.block.map(|b| b.blocks()).filter(|&n| n != 0).map(|n| n as u64 * 512);
                let since = thyra_kernel::dev::owner(d).map(|o| o.since).or_else(|| mounts().mount_of(d).map(|(_, t)| t));
                // The line ends with the node and what the tree calls
                // it: the board's `label` on the node, else its
                // `compatible`. A driver without a node shows its own
                // sentence, which is the sign the fragment lacks one.
                let mut tail = [0u8; 200];
                let mut w = BufWriter { buf: &mut tail, len: 0 };
                use core::fmt::Write;
                let _ = match d.node {
                    Some(node) => write!(w, "{:<18} {}", &node[1..], node_label(node).unwrap_or("")),
                    None => write!(w, "{:<18} {}", "-", d.info),
                };
                let len = w.len;
                let tail = core::str::from_utf8(&tail[..len]).unwrap_or("?");
                ls_line(LsEntry { kind, mode, owner: holder_name(d), size, since, name: d.name, tail });
            }
            if n == 0 {
                kprintln!("  (no devices registered on this core)");
            }
        }
        "/mnt" => {
            let mut n = 0;
            ls_header("");
            // The root volume is mounted at `/`, so it is not here.
            // Listing it under `/mnt` would name a directory that does
            // not exist, and `cd` into it would fail.
            for name in mounts().names().filter(|n| *n != mounts::ROOT) {
                ls_line(LsEntry::dir(name));
                n += 1;
            }
            if n == 0 {
                kprintln!("  (nothing mounted; try `mount`)");
            }
        }
        p if p == "/sys" || p.starts_with("/sys/") => {
            let Some(fdt) = fdt() else {
                return kprintln!("no device tree on this kernel");
            };
            let node = p.strip_prefix("/sys").unwrap_or("/");
            if let Err(e) = dt_ls(&fdt, if node.is_empty() { "/" } else { node }) {
                kprintln!("ls: malformed tree ({e:?})");
            }
        }
        // Under `/mnt/<name>`, or anywhere on the root volume. The
        // header waits until the path is known to resolve, so a
        // mistyped path gets a sentence rather than a column heading
        // over nothing.
        p => {
            let mut headed = false;
            let r = with_volume(p, |vol, inner| {
                vol.list(inner, |e| {
                    if !headed {
                        ls_header("");
                        headed = true;
                    }
                    ls_line(entry_line(e));
                })
            });
            match r {
                Err(msg) => kprintln!("ls: {msg}"),
                Ok(Err(e)) => kprintln!("ls: {e:?}"),
                // An empty directory is still a directory: say so with
                // the heading it would have had.
                Ok(Ok(())) if !headed => ls_header(""),
                Ok(Ok(())) => {}
            }
        }
    }
});

thyra_cmd::command!("cat", "cat <path>: a file, a device, a tree node", |args| {
    if args.trim().is_empty() {
        return kprintln!("usage: cat </dev/x | /sys/node | a file on a volume>");
    }
    let Some(resolved) = resolve(args.trim()) else {
        return kprintln!("cat: path too long");
    };
    let path = resolved.as_str();
    if let Some(name) = path.strip_prefix("/dev/") {
        return match thyra_kernel::dev::by_name(name.trim_end_matches('/')) {
            Some(d) => {
                kprintln!("{} ({}): {}", d.name, d.class.as_str(), d.info);
                if let Some(node) = d.node {
                    match node_label(node) {
                        Some(l) => kprintln!("  node /sys{node} ({l})"),
                        None => kprintln!("  node /sys{node}"),
                    }
                }
                if let Some(o) = thyra_kernel::dev::owner(d) {
                    kprintln!("  held by {} (thread {}) since {}", o.name, o.thread.index(), Since(o.since));
                } else if let Some((m, since)) = mounts().mount_of(d) {
                    let mut at = [0u8; 32];
                    let n = mounts::mount_path(m, &mut at);
                    kprintln!("  mounted at {} since {}", core::str::from_utf8(&at[..n]).unwrap_or("?"), Since(since));
                }
                // What it is, then what it is doing.
                if let Some(status) = d.status {
                    status();
                }
            }
            None => kprintln!("cat: no such device"),
        };
    }
    if let Some(node) = path.strip_prefix("/sys") {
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

/// How many bytes the host sends between acknowledgements.
///
/// There is no flow control on the wire, so the board acknowledges each
/// chunk and the host waits: the transfer then runs at whatever speed
/// the flash manages. Writing is slow, a littlefs commit on the
/// FRDM-MCXN947's NOR erases a sector at 56 ms, and a chunk arrives in
/// under 20 ms at 115200, so the reader is the slow end by a wide
/// margin.
///
/// Half the console's input buffer, so a chunk still fits with room to
/// spare if the reader is late to it.
const RECV_CHUNK: usize = 256;

thyra_cmd::command!("recv", "recv <path>: receive a file from the host over this console", |args| {
    if args.trim().is_empty() {
        return kprintln!("usage: recv <path> (the host sends the size, then the bytes)");
    }
    let Some(resolved) = resolve(args.trim()) else {
        return kprintln!("recv: path too long");
    };
    let path = resolved.as_str();

    // The protocol, in full: the board says READY, the host sends a
    // decimal byte count and a newline, and then the bytes, waiting for
    // an ACK after each chunk. The board ends with the length and an
    // FNV-1a of what it wrote, which is the same number `fsum` prints,
    // so a transfer can be checked afterwards by hand.
    kprintln!("RECV READY");
    let mut line = [0u8; 16];
    let mut n = 0;
    loop {
        let b = console::stdin_read();
        if b == b'\n' || b == b'\r' {
            break;
        }
        if n < line.len() {
            line[n] = b;
            n += 1;
        }
    }
    let Ok(size) = core::str::from_utf8(&line[..n]).unwrap_or("").trim().parse::<usize>() else {
        return kprintln!("RECV ERR size");
    };

    let mut hash: u32 = 0x811C_9DC5;
    let mut done = 0usize;
    // The volume stays borrowed for the whole transfer, so the file is
    // written as it arrives and nothing has to be held in RAM. The
    // board is the slow end and the host waits for it.
    let r = with_volume(path, |vol, inner| {
        let mut w = match vol.create(inner) {
            Ok(w) => w,
            Err(e) => return Err(e),
        };
        // Opening the file touches the flash, and the host must not be
        // sending while that happens: the input buffer is finite and
        // the receive interrupt drops what will not fit. So the board
        // says when it is actually ready for bytes, not merely for a
        // size.
        kprintln!("RECV OPEN");
        let mut buf = [0u8; RECV_CHUNK];
        while done < size {
            let want = RECV_CHUNK.min(size - done);
            for slot in buf.iter_mut().take(want) {
                *slot = console::stdin_read();
            }
            for &b in &buf[..want] {
                hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
            }
            w.write(vol, &buf[..want])?;
            done += want;
            kprintln!("RECV ACK {done}");
        }
        w.finish(vol)
    });
    match r {
        Err(msg) => kprintln!("RECV ERR {msg}"),
        Ok(Err(e)) => kprintln!("RECV ERR {}", copy_err(e)),
        Ok(Ok(_)) => kprintln!("RECV DONE {done} {hash:#010x}"),
    }
});

thyra_cmd::command!("fsum", "fsum <file>: FNV-1a checksum of a file on a volume", |args| {
    if args.trim().is_empty() {
        return kprintln!("usage: fsum <file> (a path on a mounted volume)");
    }
    let Some(resolved) = resolve(args.trim()) else {
        return kprintln!("fsum: path too long");
    };
    let path = resolved.as_str();
    let mut hash: u32 = 0x811C_9DC5;
    let mut bytes = 0usize;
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

