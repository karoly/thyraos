//! Host-side tests: mkfs into RAM, mount, and read everything back.
//! Two `#[ignore]` tests bridge to independent implementations:
//! `dump_image` writes the demo image to a file for `hdiutil attach`,
//! and `read_external_image` mounts any image named in THYRA_FS_IMG
//! (e.g. one made by newfs_msdos) to prove the reader against foreign
//! formatters.

use super::*;
use crate::mkfs::{self, mkfs_demo, pattern_byte};

struct RamDisk(Vec<u8>);

impl RamDisk {
    fn new(blocks: usize) -> RamDisk {
        RamDisk(vec![0; blocks * 512])
    }
}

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

fn demo_volume() -> Volume<RamDisk> {
    let mut disk = RamDisk::new(2048 + 131_072);
    mkfs_demo(&mut disk).unwrap();
    Volume::mount(disk).unwrap()
}

fn names(v: &mut Volume<RamDisk>, path: &str) -> Vec<(String, bool, u32)> {
    let mut out = Vec::new();
    v.list(path, |e| out.push((e.name().to_string(), e.is_dir, e.size))).unwrap();
    out
}

fn read_all(v: &mut Volume<RamDisk>, path: &str) -> Vec<u8> {
    let mut data = Vec::new();
    v.read_with(path, |chunk| {
        data.extend_from_slice(chunk);
        true
    })
    .unwrap();
    data
}

#[test]
fn mounts_as_fat16_with_label() {
    let v = demo_volume();
    assert_eq!(v.kind(), FatKind::Fat16);
    assert_eq!(v.label(), "THYRAOS");
    assert_eq!(v.cluster_bytes(), 4096);
}

#[test]
fn lists_root_with_long_names() {
    let mut v = demo_volume();
    let root = names(&mut v, "/");
    let entries: Vec<&str> = root.iter().map(|(n, _, _)| n.as_str()).collect();
    assert_eq!(
        entries,
        ["readme.txt", "docs", "long-filename-test.txt", "pattern.bin"]
    );
    assert!(root[1].1, "docs must list as a directory");
    assert_eq!(root[0].2, mkfs::README_TEXT.len() as u32);
}

#[test]
fn reads_files_in_root_and_subdir() {
    let mut v = demo_volume();
    assert_eq!(read_all(&mut v, "/readme.txt"), mkfs::README_TEXT);
    assert_eq!(read_all(&mut v, "/docs/notes.txt"), mkfs::NOTES_TEXT);
}

#[test]
fn long_name_and_alias_both_resolve() {
    let mut v = demo_volume();
    assert_eq!(read_all(&mut v, "/long-filename-test.txt"), mkfs::LFN_TEXT);
    assert_eq!(read_all(&mut v, "/LONGFI~1.TXT"), mkfs::LFN_TEXT);
    assert_eq!(read_all(&mut v, "/LONG-FILENAME-TEST.TXT"), mkfs::LFN_TEXT);
}

#[test]
fn multi_cluster_chain_reads_intact() {
    let mut v = demo_volume();
    let data = read_all(&mut v, "/pattern.bin");
    assert_eq!(data.len() as u32, mkfs::PATTERN_LEN);
    for (i, &b) in data.iter().enumerate() {
        assert_eq!(b, pattern_byte(i as u32), "byte {i}");
    }
}

#[test]
fn early_stop_and_errors() {
    let mut v = demo_volume();
    let mut seen = 0usize;
    v.read_with("/pattern.bin", |chunk| {
        seen += chunk.len();
        false
    })
    .unwrap();
    assert_eq!(seen, 512, "callback returning false stops after one sector");

    assert!(matches!(v.read_with("/nope.txt", |_| true), Err(FsError::NotFound)));
    assert!(matches!(v.read_with("/docs", |_| true), Err(FsError::IsADirectory)));
    assert!(matches!(v.list("/readme.txt", |_| ()), Err(FsError::NotADirectory)));
}

#[test]
fn unformatted_device_is_rejected() {
    assert!(matches!(
        Volume::mount(RamDisk::new(64)),
        Err(FsError::NoFilesystem)
    ));
}

/// `cargo test -p thyra-fs -- --ignored dump_image` writes the demo
/// image somewhere an independent FAT implementation can mount it
/// (macOS: `hdiutil attach -imagekey diskimage-class=CRawDiskImage`).
#[test]
#[ignore]
fn dump_image() {
    let mut disk = RamDisk::new(2048 + 131_072);
    mkfs_demo(&mut disk).unwrap();
    let path = std::env::temp_dir().join("thyra-fat-demo.img");
    std::fs::write(&path, &disk.0).unwrap();
    println!("demo image: {}", path.display());
}

/// Point THYRA_FS_IMG at a raw image made by another formatter
/// (newfs_msdos, mkfs.vfat) and this lists its root and reads the
/// first file it finds, proving the reader against foreign volumes.
#[test]
#[ignore]
fn read_external_image() {
    let Ok(path) = std::env::var("THYRA_FS_IMG") else {
        println!("THYRA_FS_IMG not set; skipping");
        return;
    };
    let data = std::fs::read(&path).unwrap();
    let mut disk = RamDisk(data);
    disk.0.resize(disk.0.len().div_ceil(512) * 512, 0);
    let mut v = Volume::mount(disk).unwrap();
    println!("mounted {:?}, label '{}'", v.kind(), v.label());
    // Walk root and one level of subdirectories, fully reading every
    // file and asserting the byte count matches the directory entry.
    let mut files: Vec<(String, u32)> = Vec::new();
    let mut dirs: Vec<String> = Vec::new();
    v.list("/", |e| {
        println!("  {:>9}  {}{}", e.size, e.name(), if e.is_dir { "/" } else { "" });
        if e.is_dir {
            dirs.push(format!("/{}", e.name()));
        } else {
            files.push((format!("/{}", e.name()), e.size));
        }
    })
    .unwrap();
    for d in dirs {
        v.list(&d, |e| {
            println!("  {:>9}  {d}/{}{}", e.size, e.name(), if e.is_dir { "/" } else { "" });
            if !e.is_dir && e.name() != "." && e.name() != ".." {
                files.push((format!("{d}/{}", e.name()), e.size));
            }
        })
        .unwrap();
    }
    for (path, size) in files {
        let mut data = Vec::new();
        v.read_with(&path, |c| {
            data.extend_from_slice(c);
            true
        })
        .unwrap();
        assert_eq!(data.len() as u32, size, "{path}");
        println!("read {} bytes of {path}: {:?}", data.len(), &data[..data.len().min(40)]);
    }
}
