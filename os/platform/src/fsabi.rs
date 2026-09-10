//! The filesystem side of the application ABI (ADR 0002). The kernel
//! owns the ABI table but not the filesystem, so it exposes `fs_*`
//! shims that call the [`FsHooks`] this module installs. Here live the
//! open-handle pools (the `Vol` cursors and writers the kernel cannot
//! name), the routing through the mount table, and the mapping from the
//! rich [`FsError`] to the flat [`AbiError`] that crosses the boundary.
//!
//! Handles are sequential: a read cursor advances, a write appends,
//! `close` commits. The pools are fixed (no allocator). A write handle
//! carries a whole `FileWriter` (~0.5 KB), so writers get a small pool
//! of their own and reads and directories a larger, cheap one, rather
//! than sizing every slot for a writer: 16 handles that fit the tight
//! boards. A handle records its owning thread, and a dead owner's slot
//! is reclaimed lazily when a pool is under pressure. A first-cut read
//! re-walks to the cursor offset each call; a resumable reader is a
//! later optimization.

use thyra_api::{AbiDirEntry, AbiError, AbiStat, O_WRITE};
use thyra_fs::FsError;
use thyra_kernel::api::{set_fs_hooks, FsHooks};
use thyra_kernel::sched;
use thyra_kernel::sync::Mutex;

use crate::mounts::{mounts, Mounts, Vol, Writer};

/// Read and directory handles: cheap, so there are many.
const NREAD: usize = 12;
/// Write handles: each holds a `FileWriter`, so there are few.
const NWRITE: usize = 4;
/// The longest path the ABI stores per handle: the namespace's own
/// limit, shared with the shell's working directory.
use crate::PATH_MAX as PMAX;

struct Path {
    buf: [u8; PMAX],
    len: usize,
}

impl Path {
    fn new(s: &str) -> Option<Path> {
        if s.len() > PMAX {
            return None;
        }
        let mut buf = [0u8; PMAX];
        buf[..s.len()].copy_from_slice(s.as_bytes());
        Some(Path { buf, len: s.len() })
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

/// A read or a directory cursor.
enum Rd {
    Read { path: Path, offset: u32, owner: (u32, u32) },
    Dir { path: Path, index: u32, owner: (u32, u32) },
}

impl Rd {
    fn owner(&self) -> (u32, u32) {
        match self {
            Rd::Read { owner, .. } | Rd::Dir { owner, .. } => *owner,
        }
    }
}

struct Wr {
    path: Path,
    writer: Writer,
    owner: (u32, u32),
}

static READERS: Mutex<[Option<Rd>; NREAD]> = Mutex::new([const { None }; NREAD]);
static WRITERS: Mutex<[Option<Wr>; NWRITE]> = Mutex::new([const { None }; NWRITE]);

/// Install this image's filesystem implementation into the kernel ABI.
pub fn install() {
    static HOOKS: FsHooks = FsHooks {
        open,
        read,
        write,
        close,
        opendir,
        readdir,
        stat,
        mkdir,
        rmdir,
        remove,
        rename,
    };
    set_fs_hooks(&HOOKS);
}

// ---- handle encoding: readers 0..NREAD, writers NREAD..NREAD+NWRITE ---------

fn read_handle(i: usize) -> i32 {
    i as i32
}
fn write_handle(i: usize) -> i32 {
    (NREAD + i) as i32
}
fn as_read(handle: i32) -> Option<usize> {
    usize::try_from(handle).ok().filter(|&i| i < NREAD)
}
fn as_write(handle: i32) -> Option<usize> {
    usize::try_from(handle).ok().filter(|&i| (NREAD..NREAD + NWRITE).contains(&i)).map(|i| i - NREAD)
}

// ---- error mapping ---------------------------------------------------------

fn map_err(e: FsError) -> AbiError {
    match e {
        FsError::Io(_) => AbiError::Io,
        FsError::NoFilesystem => AbiError::NoFilesystem,
        FsError::Unsupported(_) => AbiError::Unsupported,
        FsError::NotFound => AbiError::NotFound,
        FsError::NotADirectory => AbiError::NotADirectory,
        FsError::IsADirectory => AbiError::IsADirectory,
        FsError::Corrupt => AbiError::Corrupt,
        FsError::Full => AbiError::Full,
        FsError::NotEmpty => AbiError::NotEmpty,
    }
}

fn ecode(e: AbiError) -> i32 {
    -e.code()
}

/// Flatten a routing failure plus a unit filesystem result into a code.
fn done(r: Result<Result<(), FsError>, &'static str>) -> i32 {
    match r {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => ecode(map_err(e)),
        Err(_) => ecode(AbiError::NotFound),
    }
}

// ---- stat ------------------------------------------------------------------

/// Fill an [`AbiStat`] for `path`: the volume root is a directory, any
/// other path is found by listing its parent and matching the last
/// component (the filesystem layer has no direct stat).
fn stat_of(path: &str, out: &mut AbiStat) -> i32 {
    let Some((_, inner)) = crate::mounts::split(path) else {
        return ecode(AbiError::Inval);
    };
    if inner.is_empty() {
        out.size = 0;
        out.is_dir = 1;
        return 0;
    }
    let (parent, base) = match path.rfind('/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => return ecode(AbiError::Inval),
    };
    let mut found: Option<(bool, u32)> = None;
    let r = mounts().with(parent, |vol, pinner| {
        vol.list(pinner, |e| {
            if e.name() == base {
                found = Some((e.is_dir, e.size));
            }
        })
    });
    match r {
        Ok(Ok(())) => match found {
            Some((is_dir, size)) => {
                out.size = size;
                out.is_dir = is_dir as u32;
                0
            }
            None => ecode(AbiError::NotFound),
        },
        Ok(Err(e)) => ecode(map_err(e)),
        Err(_) => ecode(AbiError::NotFound),
    }
}

// ---- the hooks -------------------------------------------------------------

fn open(path: &str, flags: u32) -> i32 {
    let owner = sched::current_owner();
    let Some(p) = Path::new(path) else { return ecode(AbiError::Inval) };
    if flags & O_WRITE != 0 {
        match mounts().with(path, |vol, inner| vol.create(inner)) {
            Ok(Ok(writer)) => {
                let mut pool = WRITERS.lock();
                match free_write(&mut pool) {
                    Some(i) => {
                        pool[i] = Some(Wr { path: p, writer, owner });
                        write_handle(i)
                    }
                    None => ecode(AbiError::Handle),
                }
            }
            Ok(Err(e)) => ecode(map_err(e)),
            Err(_) => ecode(AbiError::NotFound),
        }
    } else {
        let mut st = AbiStat::default();
        let s = stat_of(path, &mut st);
        if s < 0 {
            return s;
        }
        if st.is_dir != 0 {
            return ecode(AbiError::IsADirectory);
        }
        let mut pool = READERS.lock();
        match free_read(&mut pool) {
            Some(i) => {
                pool[i] = Some(Rd::Read { path: p, offset: 0, owner });
                read_handle(i)
            }
            None => ecode(AbiError::Handle),
        }
    }
}

/// A free reader slot, reclaiming any dead-owner slots first.
fn free_read(pool: &mut [Option<Rd>; NREAD]) -> Option<usize> {
    if let Some(i) = pool.iter().position(|s| s.is_none()) {
        return Some(i);
    }
    for s in pool.iter_mut() {
        if let Some(rd) = s {
            let (idx, gen) = rd.owner();
            if !sched::owner_alive(idx, gen) {
                *s = None;
            }
        }
    }
    pool.iter().position(|s| s.is_none())
}

/// A free writer slot; a reclaimed writer is abandoned, not committed.
fn free_write(pool: &mut [Option<Wr>; NWRITE]) -> Option<usize> {
    if let Some(i) = pool.iter().position(|s| s.is_none()) {
        return Some(i);
    }
    for s in pool.iter_mut() {
        if let Some(wr) = s {
            if !sched::owner_alive(wr.owner.0, wr.owner.1) {
                *s = None;
            }
        }
    }
    pool.iter().position(|s| s.is_none())
}

fn read(handle: i32, buf: &mut [u8]) -> i32 {
    let Some(i) = as_read(handle) else { return ecode(AbiError::Handle) };
    let mut pool = READERS.lock();
    let Some(Rd::Read { path, offset, .. }) = pool[i].as_mut() else {
        return ecode(AbiError::Handle);
    };
    let at = *offset;
    let full = path.as_str();
    let r = mounts().with(full, |vol, inner| read_at(vol, inner, at, buf));
    match r {
        Ok(Ok(n)) => {
            *offset = at + n as u32;
            n as i32
        }
        Ok(Err(e)) => ecode(map_err(e)),
        Err(_) => ecode(AbiError::NotFound),
    }
}

/// Read up to `buf.len()` bytes of `inner` starting at `at`, over the
/// existing sequential read. O(at) per call (ADR 0002).
fn read_at(vol: &mut Vol, inner: &str, at: u32, buf: &mut [u8]) -> Result<usize, FsError> {
    let mut pos = 0u32;
    let mut copied = 0usize;
    vol.read_with(inner, |chunk| {
        let start = pos;
        let end = pos + chunk.len() as u32;
        if end > at && copied < buf.len() {
            let from = at.saturating_sub(start) as usize;
            let n = (chunk.len() - from).min(buf.len() - copied);
            buf[copied..copied + n].copy_from_slice(&chunk[from..from + n]);
            copied += n;
        }
        pos = end;
        copied < buf.len()
    })?;
    Ok(copied)
}

fn write(handle: i32, buf: &[u8]) -> i32 {
    let Some(i) = as_write(handle) else { return ecode(AbiError::Handle) };
    let mut pool = WRITERS.lock();
    let Some(wr) = pool[i].as_mut() else { return ecode(AbiError::Handle) };
    let full = wr.path.as_str();
    let writer = &mut wr.writer;
    let r = mounts().with(full, |vol, _| writer.write(vol, buf));
    match r {
        Ok(Ok(())) => buf.len() as i32,
        Ok(Err(e)) => ecode(map_err(e)),
        Err(_) => ecode(AbiError::NotFound),
    }
}

fn close(handle: i32) -> i32 {
    if let Some(i) = as_read(handle) {
        READERS.lock()[i] = None;
        return 0;
    }
    let Some(i) = as_write(handle) else { return ecode(AbiError::Handle) };
    let taken = WRITERS.lock()[i].take();
    match taken {
        Some(wr) => {
            let full = wr.path.as_str();
            let writer = wr.writer;
            done(mounts().with(full, |vol, _| writer.finish(vol).map(|_| ())))
        }
        None => ecode(AbiError::Handle),
    }
}

fn opendir(path: &str) -> i32 {
    let owner = sched::current_owner();
    let Some(p) = Path::new(path) else { return ecode(AbiError::Inval) };
    let mut st = AbiStat::default();
    let s = stat_of(path, &mut st);
    if s < 0 {
        return s;
    }
    if st.is_dir == 0 {
        return ecode(AbiError::NotADirectory);
    }
    let mut pool = READERS.lock();
    match free_read(&mut pool) {
        Some(i) => {
            pool[i] = Some(Rd::Dir { path: p, index: 0, owner });
            read_handle(i)
        }
        None => ecode(AbiError::Handle),
    }
}

fn readdir(handle: i32, out: &mut AbiDirEntry) -> i32 {
    let Some(i) = as_read(handle) else { return ecode(AbiError::Handle) };
    let mut pool = READERS.lock();
    let Some(Rd::Dir { path, index, .. }) = pool[i].as_mut() else {
        return ecode(AbiError::Handle);
    };
    let want = *index;
    let full = path.as_str();
    let mut seen = 0u32;
    let mut hit = false;
    let r = mounts().with(full, |vol, inner| {
        vol.list(inner, |e| {
            if seen == want {
                let n = (e.name_len as usize).min(64);
                out.name[..n].copy_from_slice(&e.name[..n]);
                out.name_len = n as u32;
                out.is_dir = e.is_dir as u32;
                out.size = e.size;
                hit = true;
            }
            seen += 1;
        })
    });
    match r {
        Ok(Ok(())) => {
            if hit {
                *index = want + 1;
                0
            } else {
                1
            }
        }
        Ok(Err(e)) => ecode(map_err(e)),
        Err(_) => ecode(AbiError::NotFound),
    }
}

fn stat(path: &str, out: &mut AbiStat) -> i32 {
    stat_of(path, out)
}

fn mkdir(path: &str) -> i32 {
    done(mounts().with(path, |vol, inner| vol.mkdir(inner)))
}

fn rmdir(path: &str) -> i32 {
    done(mounts().with(path, |vol, inner| vol.rmdir(inner)))
}

fn remove(path: &str) -> i32 {
    done(mounts().with(path, |vol, inner| vol.remove(inner)))
}

fn rename(from: &str, to: &str) -> i32 {
    let (Some((fvol, _)), Some((tvol, tinner))) = (crate::mounts::split(from), crate::mounts::split(to)) else {
        return ecode(AbiError::Inval);
    };
    if fvol != tvol {
        // Cross-volume move is not one filesystem's rename; an app
        // composes it from open+read+write, as the shell's `mv` does.
        return ecode(AbiError::Unsupported);
    }
    done(mounts().with(from, |vol, finner| vol.rename(finner, tinner)))
}
