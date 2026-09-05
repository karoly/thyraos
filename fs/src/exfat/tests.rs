//! The exFAT reader against a volume macOS's own formatter and driver
//! wrote: `newfs_exfat`, then files copied in through the mounted
//! image. Skipped where those tools are absent.

use crate::{Kind, Volume};
use std::path::Path;
use std::process::Command;
use std::string::{String, ToString};
use std::vec::Vec;
use thyra_hal::{BlockDevice, BusError};

struct RamDisk(Vec<u8>);

impl BlockDevice for RamDisk {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError> {
        let off = lba as usize * 512;
        buf.copy_from_slice(&self.0[off..off + 512]);
        Ok(())
    }
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError> {
        let off = lba as usize * 512;
        self.0[off..off + 512].copy_from_slice(buf);
        Ok(())
    }
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len as u32).map(|i| (i.wrapping_mul(31) ^ (i >> 8)) as u8).collect()
}

const IMG: &str = "../target/ref-exfat.img";
const MANY: usize = 1200;

fn sh(cmd: &str, args: &[&str]) -> String {
    let out = Command::new(cmd).args(args).output().expect(cmd);
    assert!(out.status.success(), "{cmd} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// A 64 MiB exFAT image with known contents, or `None` without the
/// macOS tools. Built once per test binary run.
fn reference_image() -> Option<Vec<u8>> {
    if !Path::new("/sbin/newfs_exfat").exists() || !Path::new("/usr/bin/hdiutil").exists() {
        eprintln!("skipping: no newfs_exfat/hdiutil here");
        return None;
    }
    static BUILT: std::sync::Once = std::sync::Once::new();
    BUILT.call_once(|| {
        let f = std::fs::File::create(IMG).unwrap();
        f.set_len(64 * 1024 * 1024).unwrap();
        drop(f);
        let raw = sh("hdiutil", &["attach", "-imagekey", "diskimage-class=CRawDiskImage", "-nomount", IMG]);
        let dev = raw.split_whitespace().next().unwrap().to_string();
        sh("newfs_exfat", &["-v", "THYRATEST", &dev]);
        sh("hdiutil", &["detach", &dev]);
        let mounted = sh("hdiutil", &["attach", "-imagekey", "diskimage-class=CRawDiskImage", IMG]);
        let mp = mounted.lines().last().unwrap();
        let mp = mp[mp.find("/Volumes/").expect("mount point")..].trim().to_string();
        std::fs::write(format!("{mp}/readme.txt"), b"hello exfat\n").unwrap();
        std::fs::write(format!("{mp}/A Long File Name With Spaces.bin"), pattern(100_000)).unwrap();
        std::fs::write(format!("{mp}/empty.bin"), b"").unwrap();
        std::fs::create_dir_all(format!("{mp}/docs/nested")).unwrap();
        std::fs::write(format!("{mp}/docs/nested/deep.txt"), b"deep\n").unwrap();
        std::fs::create_dir(format!("{mp}/many")).unwrap();
        for i in 0..MANY {
            std::fs::write(format!("{mp}/many/f{i:04}.txt"), b"x").unwrap();
        }
        sh("sync", &[]);
        sh("hdiutil", &["detach", &mp]);
    });
    Some(std::fs::read(IMG).unwrap())
}

fn mounted() -> Option<Volume<RamDisk>> {
    let img = reference_image()?;
    Some(Volume::mount(RamDisk(img)).expect("mount"))
}

fn names(v: &mut Volume<RamDisk>, path: &str) -> Vec<(String, bool, u32)> {
    let mut out = Vec::new();
    v.list(path, |e| out.push((e.name().to_string(), e.is_dir, e.size))).unwrap();
    out.sort();
    out
}

fn read_all(v: &mut Volume<RamDisk>, path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    v.read_with(path, |c| {
        out.extend_from_slice(c);
        true
    })
    .unwrap();
    out
}

#[test]
fn mounts_with_kind_label_and_a_sane_cluster_size() {
    let Some(v) = mounted() else { return };
    assert_eq!(v.kind(), Kind::ExFat);
    assert_eq!(v.label(), "THYRATEST");
    assert!(v.cluster_bytes() >= 512 && v.cluster_bytes().is_power_of_two());
    assert!(v.total_data_clusters() > 0);
}

#[test]
fn lists_the_root_with_long_names_and_sizes() {
    let Some(mut v) = mounted() else { return };
    let got = names(&mut v, "/");
    let expect = [
        ("A Long File Name With Spaces.bin".to_string(), false, 100_000u32),
        ("docs".to_string(), true, 0),
        ("empty.bin".to_string(), false, 0),
        ("many".to_string(), true, 0),
        ("readme.txt".to_string(), false, 12),
    ];
    // macOS may add its own metadata files; ours must all be there.
    for e in expect.iter() {
        let hit = got.iter().find(|g| g.0 == e.0).unwrap_or_else(|| panic!("missing {}", e.0));
        assert_eq!(hit.1, e.1, "{}", e.0);
        if !e.1 {
            assert_eq!(hit.2, e.2, "{}", e.0);
        }
    }
}

#[test]
fn reads_a_multi_cluster_file_and_an_empty_one() {
    let Some(mut v) = mounted() else { return };
    assert_eq!(read_all(&mut v, "/A Long File Name With Spaces.bin"), pattern(100_000));
    assert_eq!(read_all(&mut v, "/readme.txt"), b"hello exfat\n");
    assert!(read_all(&mut v, "/empty.bin").is_empty());
}

#[test]
fn resolves_nested_paths_case_insensitively() {
    let Some(mut v) = mounted() else { return };
    assert_eq!(read_all(&mut v, "/docs/nested/deep.txt"), b"deep\n");
    assert_eq!(read_all(&mut v, "/DOCS/Nested/DEEP.TXT"), b"deep\n");
    assert_eq!(read_all(&mut v, "/a long file name with spaces.BIN").len(), 100_000);
    assert!(matches!(v.read_with("/docs", |_| true), Err(crate::FsError::IsADirectory)));
    assert!(matches!(v.list("/readme.txt", |_| ()), Err(crate::FsError::NotADirectory)));
    assert!(matches!(v.list("/nope", |_| ()), Err(crate::FsError::NotFound)));
}

#[test]
fn a_directory_spanning_many_clusters_lists_everything() {
    let Some(mut v) = mounted() else { return };
    let got = names(&mut v, "/many");
    let ours = got.iter().filter(|g| g.0.starts_with('f') && g.0.ends_with(".txt")).count();
    assert_eq!(ours, MANY);
    assert_eq!(read_all(&mut v, "/many/f0777.txt"), b"x");
}

#[test]
fn free_space_comes_from_the_bitmap() {
    let Some(mut v) = mounted() else { return };
    let total = v.total_data_clusters();
    let free = v.free_clusters().unwrap();
    assert_eq!(free, v.count_free_clusters().unwrap());
    assert!(free < total, "something is allocated");
    let used_bytes = (total - free) as u64 * v.cluster_bytes() as u64;
    assert!(used_bytes >= 100_000 + MANY as u64, "at least the data we wrote");
    assert!(used_bytes < 32 * 1024 * 1024, "and not half the volume");
}
