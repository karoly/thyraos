//! Recursive file operations: the walk behind `cp -r`, `mv -r` and
//! `rm -r`.
//!
//! Everything here is iterative and allocation-free. The only state a
//! walk carries is one path buffer per side plus a per-level cursor,
//! which is what keeps these usable from the shell's stack.

use crate::mounts::Vol;
use thyra_fs::{Entry, FsError, NAME_MAX};

/// Longest path a walk builds, matching the shell's own limit.
const PATH_MAX: usize = 96;

/// Deepest nesting a copy follows. A delete needs no such limit (it
/// carries no per-level state and the path length bounds it), but a
/// copy keeps one cursor per level, so the array has to end somewhere.
const MAX_DEPTH: usize = 16;

/// What a walk touched, for the caller to report.
#[derive(Clone, Copy, Default, Debug)]
pub struct Count {
    pub files: u32,
    pub dirs: u32,
    pub bytes: u32,
}

/// A path inside one volume, grown and trimmed as the walk moves. Paths
/// here are relative to the volume root, so the empty string is that
/// root and no component ever carries a leading slash.
struct Path {
    buf: [u8; PATH_MAX],
    len: usize,
}

impl Path {
    fn new(start: &str) -> Result<Self, FsError> {
        let mut p = Path { buf: [0; PATH_MAX], len: 0 };
        p.append(start.as_bytes())?;
        Ok(p)
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    fn append(&mut self, bytes: &[u8]) -> Result<(), FsError> {
        if self.len + bytes.len() > PATH_MAX {
            return Err(FsError::Unsupported("path too long"));
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }

    /// Descend into `name`. The separator is skipped at the volume root,
    /// whose path is the empty string.
    fn push(&mut self, name: &str) -> Result<(), FsError> {
        if self.len > 0 {
            self.append(b"/")?;
        }
        self.append(name.as_bytes())
    }

    fn truncate(&mut self, len: usize) {
        self.len = len;
    }
}

/// One directory entry, copied out of the `list` callback so the volume
/// is free again before the walk acts on it. Listing borrows the volume
/// for the whole callback, and every step here wants to write.
struct Found {
    name: [u8; NAME_MAX],
    len: usize,
    dir: bool,
}

impl Found {
    fn of(e: &Entry) -> Self {
        let mut f = Found { name: [0; NAME_MAX], len: e.name_len, dir: e.is_dir };
        f.name[..e.name_len].copy_from_slice(&e.name[..e.name_len]);
        f
    }

    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.len]).unwrap_or("?")
    }
}

/// The `n`th entry of `path`, or `None` past the end. `list` already
/// hides `.` and `..`, so indices count real children only.
fn nth(vol: &mut Vol, path: &str, n: u32) -> Result<Option<Found>, FsError> {
    let mut seen = 0;
    let mut found = None;
    vol.list(path, |e| {
        if seen == n {
            found = Some(Found::of(e));
        }
        seen += 1;
    })?;
    Ok(found)
}

/// Whether `path` names a directory on `vol`.
fn is_dir(vol: &mut Vol, path: &str) -> Result<bool, FsError> {
    match vol.list(path, |_| {}) {
        Ok(()) => Ok(true),
        Err(FsError::NotADirectory) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Remove `root` and everything below it.
///
/// The walk always takes the *first* remaining entry rather than keeping
/// a cursor, because each step deletes something and any saved position
/// would be stale by the next one. That re-lists a directory once per
/// child, which is quadratic in a directory's width and the price of
/// needing no memory at all; trees here are small and the alternative is
/// a stack whose depth nobody can bound.
pub fn remove_tree(vol: &mut Vol, root: &str) -> Result<Count, FsError> {
    // Only a directory sends us round the tree; a plain file is one call.
    match vol.remove(root) {
        Ok(()) => return Ok(Count { files: 1, dirs: 0, bytes: 0 }),
        Err(FsError::IsADirectory) => {}
        Err(e) => return Err(e),
    }

    let mut path = Path::new(root)?;
    let base = path.len;
    let mut n = Count::default();
    loop {
        match nth(vol, path.as_str(), 0)? {
            // A subdirectory: go into it and empty that first.
            Some(e) if e.dir => path.push(e.name())?,
            Some(e) => {
                let mark = path.len;
                path.push(e.name())?;
                vol.remove(path.as_str())?;
                path.truncate(mark);
                n.files += 1;
            }
            // Empty at last: drop it and step back out.
            None => {
                vol.rmdir(path.as_str())?;
                n.dirs += 1;
                if path.len == base {
                    return Ok(n);
                }
                path.truncate(rfind_slash(path.as_str(), base));
            }
        }
    }
}

/// Where to cut a path to drop its last component, never above `floor`.
fn rfind_slash(path: &str, floor: usize) -> usize {
    match path.rfind('/') {
        Some(i) if i >= floor => i,
        _ => floor,
    }
}

/// The volumes a tree copy runs between.
///
/// One volume cannot be borrowed twice, and a cross-volume copy needs
/// both at once, so the two cases are separate constructors over one
/// walk rather than two walks.
pub enum Tree<'a> {
    Same(&'a mut Vol),
    Cross { src: &'a mut Vol, dst: &'a mut Vol },
}

impl Tree<'_> {
    fn src(&mut self) -> &mut Vol {
        match self {
            Tree::Same(v) => v,
            Tree::Cross { src, .. } => src,
        }
    }

    fn dst(&mut self) -> &mut Vol {
        match self {
            Tree::Same(v) => v,
            Tree::Cross { dst, .. } => dst,
        }
    }

    fn copy_file(&mut self, from: &str, to: &str) -> Result<u32, FsError> {
        match self {
            Tree::Same(v) => v.copy(from, to),
            Tree::Cross { src, dst } => dst.copy_from(src, from, to),
        }
    }
}

/// Copy `src` to `dst`, directories and all. `dst` must not exist: this
/// mirrors the source rather than copying into an existing directory, so
/// the destination path always says exactly what will be created.
pub fn copy_tree(t: &mut Tree, src: &str, dst: &str) -> Result<Count, FsError> {
    if !is_dir(t.src(), src)? {
        let bytes = t.copy_file(src, dst)?;
        return Ok(Count { files: 1, dirs: 0, bytes });
    }

    t.dst().mkdir(dst)?;
    let mut sp = Path::new(src)?;
    let mut dp = Path::new(dst)?;
    let (sbase, dbase) = (sp.len, dp.len);
    let mut cursor = [0u32; MAX_DEPTH];
    let mut depth = 0usize;
    let mut n = Count { files: 0, dirs: 1, bytes: 0 };

    loop {
        let here = cursor[depth];
        match nth(t.src(), sp.as_str(), here)? {
            // Done with this level: back out and resume the parent at
            // the entry after the one we descended into.
            None => {
                if depth == 0 {
                    return Ok(n);
                }
                sp.truncate(rfind_slash(sp.as_str(), sbase));
                dp.truncate(rfind_slash(dp.as_str(), dbase));
                depth -= 1;
                cursor[depth] += 1;
            }
            Some(e) if e.dir => {
                if depth + 1 >= MAX_DEPTH {
                    return Err(FsError::Unsupported("directories nested too deep"));
                }
                sp.push(e.name())?;
                dp.push(e.name())?;
                t.dst().mkdir(dp.as_str())?;
                n.dirs += 1;
                depth += 1;
                cursor[depth] = 0;
            }
            Some(e) => {
                let (ms, md) = (sp.len, dp.len);
                sp.push(e.name())?;
                dp.push(e.name())?;
                n.bytes += t.copy_file(sp.as_str(), dp.as_str())?;
                sp.truncate(ms);
                dp.truncate(md);
                n.files += 1;
                cursor[depth] += 1;
            }
        }
    }
}
