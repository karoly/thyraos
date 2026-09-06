//! Host tests against the reference implementation (littlefs-python in
//! `target/lfs-venv`, installed by hand; skipped when absent).

use crate::Volume;
use std::path::Path;
use std::process::Command;
use std::string::{String, ToString};
use std::vec::Vec;
use thyra_hal::{BusError, Flash};

pub(crate) const BS: u32 = 4096;
pub(crate) const BC: u32 = 1024; // the XMC's 4 MiB part

/// RAM flash with NOR semantics: erase to ones, program only clears.
pub(crate) struct RamFlash {
    pub data: Vec<u8>,
    pub erases: Vec<u32>,
}

impl RamFlash {
    pub fn new(blocks: u32) -> RamFlash {
        RamFlash { data: vec![0xFF; (blocks * BS) as usize], erases: vec![0; blocks as usize] }
    }
    pub fn from(img: Vec<u8>) -> RamFlash {
        let blocks = img.len() as u32 / BS;
        RamFlash { data: img, erases: vec![0; blocks as usize] }
    }
}

impl Flash for RamFlash {
    fn block_size(&self) -> u32 {
        BS
    }
    fn block_count(&self) -> u32 {
        self.data.len() as u32 / BS
    }
    fn read(&mut self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), BusError> {
        let s = (block * BS + off) as usize;
        buf.copy_from_slice(&self.data[s..s + buf.len()]);
        Ok(())
    }
    fn program(&mut self, block: u32, off: u32, data: &[u8]) -> Result<(), BusError> {
        assert!(off + data.len() as u32 <= BS, "program crosses a block");
        let s = (block * BS + off) as usize;
        for (d, b) in self.data[s..s + data.len()].iter_mut().zip(data) {
            assert_eq!(*d & *b, *b, "programming a bit from 0 to 1 at block {block} off {off}");
            *d &= *b;
        }
        Ok(())
    }
    fn erase(&mut self, block: u32) -> Result<(), BusError> {
        let s = (block * BS) as usize;
        self.data[s..s + BS as usize].fill(0xFF);
        self.erases[block as usize] += 1;
        Ok(())
    }
}

pub(crate) const PY: &str = "../../../target/lfs-venv/bin/python";

pub(crate) fn have_reference() -> bool {
    if Path::new(PY).exists() {
        return true;
    }
    eprintln!("skipping: no reference implementation (see lfs/testdata/ref.py)");
    false
}

pub(crate) fn reference(args: &[&str]) -> Vec<u8> {
    let out = Command::new(PY).arg("testdata/ref.py").args(args).output().expect("python");
    assert!(out.status.success(), "ref.py {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

pub(crate) fn pattern(len: usize) -> Vec<u8> {
    (0..len as u32).map(|i| (i.wrapping_mul(31) ^ (i >> 8)) as u8).collect()
}

fn reference_image() -> Option<Vec<u8>> {
    static IMAGE: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    IMAGE
        .get_or_init(|| {
            if !have_reference() {
                return None;
            }
            let img = "../../../target/ref-lfs.img";
            reference(&["make", img, &BS.to_string(), &BC.to_string()]);
            Some(std::fs::read(img).unwrap())
        })
        .clone()
}

fn names(v: &mut Volume<RamFlash>, path: &str) -> Vec<(String, bool, u32)> {
    let mut out = Vec::new();
    v.list(path, |e| out.push((e.name().to_string(), e.is_dir, e.size))).unwrap();
    out.sort();
    out
}

pub(crate) fn read_all(v: &mut Volume<RamFlash>, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    v.read_with(path, |c| {
        out.extend_from_slice(c);
        true
    })
    .unwrap();
    out
}

#[test]
fn mounts_a_reference_volume_and_lists_its_root() {
    let Some(img) = reference_image() else { return };
    let mut v = Volume::mount_test(RamFlash::from(img)).expect("mount");
    assert_eq!(v.block_size(), BS);
    assert_eq!(v.block_count(), BC);
    let got = names(&mut v, "/");
    assert_eq!(
        got,
        [
            ("big.bin".to_string(), false, 100_000),
            ("docs".to_string(), true, 0),
            ("empty.bin".to_string(), false, 0),
            ("many".to_string(), true, 0),
            ("readme.txt".to_string(), false, 15),
        ]
    );
}

#[test]
fn reads_inline_skip_list_and_empty_files() {
    let Some(img) = reference_image() else { return };
    let mut v = Volume::mount_test(RamFlash::from(img)).expect("mount");
    assert_eq!(read_all(&mut v, "/readme.txt"), b"hello littlefs\n");
    assert_eq!(read_all(&mut v, "/big.bin"), pattern(100_000));
    assert!(read_all(&mut v, "/empty.bin").is_empty());
    assert_eq!(read_all(&mut v, "/docs/nested/deep.txt"), b"deep\n");
}

#[test]
fn a_directory_the_reference_split_lists_every_entry() {
    let Some(img) = reference_image() else { return };
    let mut v = Volume::mount_test(RamFlash::from(img)).expect("mount");
    let got = names(&mut v, "/many");
    assert_eq!(got.len(), 300);
    assert_eq!(read_all(&mut v, "/many/f0299.txt"), b"x");
    assert!(matches!(v.list("/nope", |_| ()), Err(crate::FsError::NotFound)));
    assert!(matches!(v.read_with("/docs", |_| true), Err(crate::FsError::IsADirectory)));
    assert!(matches!(v.list("/readme.txt", |_| ()), Err(crate::FsError::NotADirectory)));
}

#[test]
fn used_blocks_cover_the_data_the_reference_wrote() {
    let Some(img) = reference_image() else { return };
    let v = Volume::mount_test(RamFlash::from(img)).expect("mount");
    let used = BC - v.free_blocks();
    // 100 000 bytes of skip list is at least 25 blocks; plus metadata.
    assert!(used >= 27 && used < 80, "used {used}");
}


// ---- the writer and the formatter ------------------------------------------

fn bufs() -> &'static crate::Buffers {
    Box::leak(Box::new(crate::Buffers::new()))
}

impl Volume<RamFlash> {
    fn mount_test(dev: RamFlash) -> Result<Self, crate::FsError> {
        Volume::mount(dev, bufs())
    }
}

fn dump(v: Volume<RamFlash>, name: &str) -> (String, Volume<RamFlash>) {
    let path = format!("../../../target/ours-lfs-{name}.img");
    let dev = v.into_device();
    std::fs::write(&path, &dev.data).unwrap();
    (path, Volume::mount_test(dev).unwrap())
}

fn ref_list(img: &str, dir: &str) -> Vec<(u8, u32, String)> {
    let out = reference(&["list", img, &BS.to_string(), &BC.to_string(), dir]);
    let mut v: Vec<(u8, u32, String)> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| {
            let mut it = l.splitn(3, ' ');
            (it.next().unwrap().parse().unwrap(), it.next().unwrap().parse().unwrap(), it.next().unwrap().to_string())
        })
        .collect();
    v.sort_by(|a, b| a.2.cmp(&b.2));
    v
}

fn ref_cat(img: &str, path: &str) -> Vec<u8> {
    reference(&["cat", img, &BS.to_string(), &BC.to_string(), path])
}

fn formatted() -> Volume<RamFlash> {
    crate::mkfs::mkfs(RamFlash::new(BC), bufs()).expect("format")
}

#[test]
fn a_volume_we_format_mounts_here_and_in_the_reference() {
    if !have_reference() {
        return;
    }
    let v = formatted();
    assert_eq!(v.free_blocks(), BC - 2);
    let (img, mut v) = dump(v, "format");
    assert!(names(&mut v, "/").is_empty());
    assert!(ref_list(&img, "/").is_empty(), "the reference mounts it and sees an empty root");
}

#[test]
fn files_we_write_read_back_here_and_in_the_reference() {
    if !have_reference() {
        return;
    }
    let mut v = formatted();
    let big = pattern(100_000);
    let small = b"forty bytes of inline data, no more.....";
    assert_eq!(small.len(), 40);
    let mut w = v.create("/small.txt").unwrap();
    w.write(&mut v, small).unwrap();
    assert_eq!(w.finish(&mut v).unwrap(), 40);
    let mut w = v.create("/big.bin").unwrap();
    for chunk in big.chunks(777) {
        w.write(&mut v, chunk).unwrap();
    }
    assert_eq!(w.finish(&mut v).unwrap(), 100_000);
    let mut w = v.create("/mid.bin").unwrap();
    w.write(&mut v, &pattern(5000)).unwrap();
    w.finish(&mut v).unwrap();
    let w = v.create("/empty").unwrap();
    assert_eq!(w.finish(&mut v).unwrap(), 0);
    v.mkdir("/docs").unwrap();
    v.mkdir("/docs/nested").unwrap();
    let mut w = v.create("/docs/nested/deep.txt").unwrap();
    w.write(&mut v, b"deep\n").unwrap();
    w.finish(&mut v).unwrap();
    let free = v.free_blocks();

    let (img, mut v) = dump(v, "write");
    assert_eq!(read_all(&mut v, "/small.txt"), small);
    assert_eq!(read_all(&mut v, "/big.bin"), big);
    assert_eq!(read_all(&mut v, "/mid.bin"), pattern(5000));
    assert!(read_all(&mut v, "/empty").is_empty());
    assert_eq!(read_all(&mut v, "/docs/nested/deep.txt"), b"deep\n");
    assert_eq!(v.free_blocks(), free, "the rebuilt used map agrees with the one we kept");

    assert_eq!(ref_cat(&img, "/small.txt"), small);
    assert_eq!(ref_cat(&img, "/big.bin"), big);
    assert_eq!(ref_cat(&img, "/mid.bin"), pattern(5000));
    assert_eq!(ref_cat(&img, "/docs/nested/deep.txt"), b"deep\n");
    let root = ref_list(&img, "/");
    assert_eq!(root.iter().map(|e| e.2.as_str()).collect::<Vec<_>>(), ["big.bin", "docs", "empty", "mid.bin", "small.txt"]);
    assert_eq!(root[0].1, 100_000);
}

#[test]
fn remove_rename_and_replace_are_seen_by_the_reference() {
    if !have_reference() {
        return;
    }
    let mut v = formatted();
    for (n, d) in [("/a.txt", &b"aaa"[..]), ("/b.txt", b"bbb"), ("/c.bin", &pattern(9000)[..])] {
        let mut w = v.create(n).unwrap();
        w.write(&mut v, d).unwrap();
        w.finish(&mut v).unwrap();
    }
    v.mkdir("/d").unwrap();
    let full = v.free_blocks();
    v.remove("/c.bin").unwrap();
    assert!(v.free_blocks() > full, "the skip list came back");
    v.rename("/a.txt", "/renamed.txt").unwrap();
    v.rename("/renamed.txt", "/d").unwrap();
    let mut w = v.create("/b.txt").unwrap();
    w.write(&mut v, b"replaced").unwrap();
    w.finish(&mut v).unwrap();
    assert!(matches!(v.remove("/d"), Err(crate::FsError::IsADirectory)));
    assert!(matches!(v.rmdir("/d"), Err(crate::FsError::NotEmpty)));
    assert!(matches!(v.read_with("/a.txt", |_| true), Err(crate::FsError::NotFound)));

    let (img, mut v) = dump(v, "remove");
    assert_eq!(read_all(&mut v, "/d/renamed.txt"), b"aaa");
    assert_eq!(read_all(&mut v, "/b.txt"), b"replaced");
    assert_eq!(ref_cat(&img, "/d/renamed.txt"), b"aaa");
    assert_eq!(ref_cat(&img, "/b.txt"), b"replaced");
    assert_eq!(ref_list(&img, "/").iter().map(|e| e.2.as_str()).collect::<Vec<_>>(), ["b.txt", "d"]);
    v.remove("/d/renamed.txt").unwrap();
    v.rmdir("/d").unwrap();
    let (img, mut v) = dump(v, "rmdir");
    assert!(matches!(v.list("/d", |_| ()), Err(crate::FsError::NotFound)));
    assert_eq!(ref_list(&img, "/").iter().map(|e| e.2.as_str()).collect::<Vec<_>>(), ["b.txt"]);
    assert_eq!(v.free_blocks(), BC - 2, "everything but the root came back");
}

#[test]
fn a_directory_we_fill_compacts_and_splits() {
    if !have_reference() {
        return;
    }
    let mut v = formatted();
    v.mkdir("/many").unwrap();
    const N: usize = 400;
    for i in 0..N {
        let mut w = v.create(&format!("/many/file-{i:04}.txt")).unwrap();
        w.write(&mut v, b"x").unwrap();
        w.finish(&mut v).unwrap();
    }
    let (img, mut v) = dump(v, "many");
    assert_eq!(names(&mut v, "/many").len(), N);
    assert_eq!(read_all(&mut v, "/many/file-0399.txt"), b"x");
    assert_eq!(ref_list(&img, "/many").len(), N, "the reference walks our split directory");
    assert_eq!(ref_cat(&img, "/many/file-0123.txt"), b"x");
    for i in 0..N {
        v.remove(&format!("/many/file-{i:04}.txt")).unwrap();
    }
    v.rmdir("/many").unwrap();
    assert_eq!(v.free_blocks(), BC - 2);
}

#[test]
fn copies_within_the_volume_and_across_formats() {
    if !have_reference() {
        return;
    }
    let mut v = formatted();
    let mut w = v.create("/src.bin").unwrap();
    w.write(&mut v, &pattern(20_000)).unwrap();
    w.finish(&mut v).unwrap();
    assert_eq!(v.copy("/src.bin", "/dst.bin").unwrap(), 20_000);
    let (img, mut v) = dump(v, "copy");
    assert_eq!(read_all(&mut v, "/dst.bin"), pattern(20_000));
    assert_eq!(ref_cat(&img, "/dst.bin"), pattern(20_000));
}

#[test]
fn the_reference_writes_into_a_volume_we_formatted_and_we_read_it() {
    if !have_reference() {
        return;
    }
    let v = formatted();
    let (img, _) = dump(v, "shared");
    // The reference adds to our volume in place.
    reference(&["mkdir", &img, &BS.to_string(), &BC.to_string(), "/theirs"]);
    reference(&["put", &img, &BS.to_string(), &BC.to_string(), "/theirs/note.txt", "from the reference"]);
    let mut v = Volume::mount_test(RamFlash::from(std::fs::read(&img).unwrap())).unwrap();
    assert_eq!(read_all(&mut v, "/theirs/note.txt"), b"from the reference");
    // And we add beside it; the reference sees both.
    let mut w = v.create("/theirs/ours.txt").unwrap();
    w.write(&mut v, b"from thyra").unwrap();
    w.finish(&mut v).unwrap();
    let (img, _) = dump(v, "shared2");
    assert_eq!(ref_cat(&img, "/theirs/ours.txt"), b"from thyra");
    assert_eq!(ref_cat(&img, "/theirs/note.txt"), b"from the reference");
}

#[test]
fn rewrites_spread_erases_across_the_chip_and_never_set_a_bit() {
    let mut v = formatted();
    for i in 0..300u32 {
        let mut w = v.create("/log.txt").unwrap();
        w.write(&mut v, &pattern(300 + (i % 7) as usize)).unwrap();
        w.finish(&mut v).unwrap();
    }
    let dev = v.into_device();
    let touched = dev.erases.iter().filter(|e| **e > 0).count();
    let max = *dev.erases.iter().max().unwrap();
    assert!(touched > 8, "erases spread over {touched} blocks");
    assert!(max < 300, "no block took every erase (max {max})");
    let mut v = Volume::mount_test(dev).unwrap();
    assert_eq!(read_all(&mut v, "/log.txt").len(), 300 + (299 % 7));
}

#[test]
fn the_first_entry_of_a_split_directory_stays_findable_after_the_board_history() {
    // The XMC NOR's sequence on 2026-09-05, replayed: 257 entries
    // added around the first one, a remount, and the first one still
    // found and removable.
    let mut v = formatted();
    let hello = pattern(702);
    let top = pattern(7724);
    v.mkdir("/bin").unwrap();
    v.write_all("/bin/hello", &hello).unwrap();
    v.write_all("/bin/top", &top).unwrap();
    v.copy("/bin/top", "/top2").unwrap();
    v.rename("/top2", "/bin/top-copy").unwrap();
    for i in 1..=86 {
        v.write_all(&format!("/bin/f{i}"), &hello).unwrap();
    }
    v.write_all("/bin/g1", &hello).unwrap();
    for i in 1..=11 {
        v.write_all(&format!("/bin/h{i}"), &hello).unwrap();
    }
    v.write_all("/h12", &hello).unwrap();
    v.remove("/h12").unwrap();
    for n in ["h13", "t13"] {
        v.write_all(&format!("/bin/{n}"), if n.starts_with('t') { &top } else { &hello }).unwrap();
    }
    v.write_all("/h14", &hello).unwrap();
    v.remove("/h14").unwrap();
    for n in ["h15", "t15", "h16", "t16"] {
        v.write_all(&format!("/bin/{n}"), if n.starts_with('t') { &top } else { &hello }).unwrap();
    }
    for i in 1..=150 {
        v.write_all(&format!("/bin/s{i}"), &hello).unwrap();
        if i % 50 == 0 {
            assert_eq!(read_all(&mut v, "/bin/hello").len(), 702, "hello findable after s{i}");
        }
    }
    let before = names(&mut v, "/bin");
    let mut v = Volume::mount_test(v.into_device()).unwrap();
    let after = names(&mut v, "/bin");
    let missing: Vec<_> = before.iter().filter(|e| !after.contains(e)).collect();
    assert_eq!(before.len(), 257, "before the remount");
    assert!(missing.is_empty(), "missing after remount: {missing:?}");
    assert_eq!(read_all(&mut v, "/bin/hello"), hello, "the first entry after a remount");
    v.remove("/bin/hello").unwrap();
}
