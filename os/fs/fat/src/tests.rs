//! Host-side tests: format a RAM disk, then exercise the writer and
//! reader against each other, including a remount between writing and
//! reading so nothing rides on in-memory state. One `#[ignore]` test
//! writes the image to a file for `hdiutil attach`, proving the
//! formatter and writer against an independent implementation; another
//! mounts any image named in THYRA_FS_IMG (e.g. made by newfs_msdos)
//! to prove the reader against foreign formatters.

use super::*;
use crate::mkfs::mkfs;
use thyra_hal::BusError;

pub(crate) struct RamDisk(pub(crate) Vec<u8>);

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

/// A device that only remembers the blocks ever written: lets a
/// multi-gigabyte format run in memory, since mkfs touches only the
/// reserved area, the FATs and the root.
struct SparseDisk {
    blocks: usize,
    written: std::collections::HashMap<u32, [u8; 512]>,
}

impl SparseDisk {
    fn new(blocks: usize) -> SparseDisk {
        SparseDisk {
            blocks,
            written: std::collections::HashMap::new(),
        }
    }
}

impl BlockDevice for SparseDisk {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError> {
        assert!((lba as usize) < self.blocks, "read past the end");
        *buf = self.written.get(&lba).copied().unwrap_or([0; 512]);
        Ok(())
    }

    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError> {
        assert!((lba as usize) < self.blocks, "write past the end");
        self.written.insert(lba, *buf);
        Ok(())
    }
}

/// The QSPI flash's shape: 4 MiB, so 1-sector clusters.
const BLOCKS: usize = 8192;

/// A formatted FAT16 RAM volume for other test modules.
pub(crate) fn fresh_fat_volume() -> Volume<RamDisk> {
    fresh_volume()
}

fn fresh_volume() -> Volume<RamDisk> {
    let mut disk = RamDisk::new(BLOCKS);
    mkfs(&mut disk, BLOCKS as u32).unwrap();
    Volume::mount(disk).unwrap()
}

/// Unmount/remount, so reads can't lean on writer state.
fn remount(v: Volume<RamDisk>) -> Volume<RamDisk> {
    Volume::mount(v.into_device()).unwrap()
}

fn names<D: BlockDevice>(v: &mut Volume<D>, path: &str) -> Vec<(String, bool, u32)> {
    let mut out = Vec::new();
    v.list(path, |e| out.push((e.name().to_string(), e.is_dir, e.size)))
        .unwrap();
    out
}

fn read_all<D: BlockDevice>(v: &mut Volume<D>, path: &str) -> Vec<u8> {
    let mut data = Vec::new();
    v.read_with(path, |chunk| {
        data.extend_from_slice(chunk);
        true
    })
    .unwrap();
    data
}

fn put<D: BlockDevice>(v: &mut Volume<D>, path: &str, data: &[u8]) {
    let mut w = v.create(path).unwrap();
    // Deliberately awkward chunking to cross sector boundaries.
    for chunk in data.chunks(199) {
        w.write(v, chunk).unwrap();
    }
    assert_eq!(w.finish(v).unwrap(), data.len() as u32);
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len as u32)
        .map(|i| (i.wrapping_mul(31) ^ (i >> 8)) as u8)
        .collect()
}

#[test]
fn formats_and_mounts() {
    let mut v = fresh_volume();
    assert_eq!(v.kind(), Kind::Fat16);
    assert_eq!(v.label(), "THYRAOS");
    assert_eq!(v.cluster_bytes(), 512);
    assert!(names(&mut v, "/").is_empty());
    let total = v.total_data_clusters();
    assert_eq!(v.free_clusters().unwrap(), total);
}

/// A 16 GB card's shape, in a sparse device.
const BIG_BLOCKS: usize = 31_116_288;

#[test]
fn a_big_device_gets_fat32_with_the_spec_cluster_size() {
    let mut disk = SparseDisk::new(BIG_BLOCKS);
    assert_eq!(mkfs(&mut disk, BIG_BLOCKS as u32).unwrap(), Kind::Fat32);
    let touched = disk.written.len();
    let mut v = Volume::mount(disk).unwrap();
    assert_eq!(v.kind(), Kind::Fat32);
    assert_eq!(v.label(), "THYRAOS");
    assert_eq!(
        v.cluster_bytes(),
        8192,
        "8 KiB clusters between 8 and 16 GiB"
    );
    assert!(
        v.total_data_clusters() > 1_800_000,
        "the whole card, not a 2 GiB cap"
    );
    assert!(names(&mut v, "/").is_empty());
    assert_eq!(
        v.free_clusters().unwrap(),
        v.total_data_clusters() - 1,
        "the root holds one cluster"
    );
    // Two FATs of about 7.3 MiB each plus the reserved area and root:
    // the format wrote nothing else.
    assert!(touched < 32_000, "mkfs touched {touched} sectors");
}

#[test]
fn fat32_files_survive_a_remount() {
    let mut disk = SparseDisk::new(BIG_BLOCKS);
    mkfs(&mut disk, BIG_BLOCKS as u32).unwrap();
    let mut v = Volume::mount(disk).unwrap();
    let data = pattern(3 * 8192 + 100); // three clusters and a tail
    let mut w = v.create("/big.bin").unwrap();
    for chunk in data.chunks(1000) {
        w.write(&mut v, chunk).unwrap();
    }
    assert_eq!(w.finish(&mut v).unwrap(), data.len() as u32);
    v.mkdir("/docs").unwrap();
    let before_free = v.free_clusters().unwrap();
    let mut v = Volume::mount(v.into_device()).unwrap();
    let mut out = Vec::new();
    v.read_with("/big.bin", |c| {
        out.extend_from_slice(c);
        true
    })
    .unwrap();
    assert_eq!(out, data);
    assert_eq!(names(&mut v, "/").len(), 2);
    assert_eq!(v.free_clusters().unwrap(), before_free);
    assert_eq!(
        v.total_data_clusters() - before_free,
        1 + 4 + 1,
        "root, four for the file, one for the directory"
    );
}

#[test]
fn fsinfo_tracks_the_fat_through_writes_frees_and_remounts() {
    let mut disk = SparseDisk::new(BIG_BLOCKS);
    mkfs(&mut disk, BIG_BLOCKS as u32).unwrap();
    let mut v = Volume::mount(disk).unwrap();
    assert_eq!(
        v.free_clusters().unwrap(),
        v.count_free_clusters().unwrap(),
        "exact from mkfs"
    );
    put(&mut v, "/a.bin", &pattern(20_000));
    v.mkdir("/d").unwrap();
    put(&mut v, "/d/b.bin", &pattern(9_000));
    v.remove("/a.bin").unwrap();
    let mut v = Volume::mount(v.into_device()).unwrap();
    let cached = v.free_clusters().unwrap();
    assert_eq!(
        cached,
        v.count_free_clusters().unwrap(),
        "FSInfo agrees with the FAT after a remount"
    );
    assert_eq!(
        v.total_data_clusters() - cached,
        1 + 1 + 2,
        "root, the directory, two clusters of b.bin"
    );
}

#[test]
fn an_unknown_fsinfo_count_is_repaired_by_the_first_scan() {
    let mut disk = SparseDisk::new(BIG_BLOCKS);
    mkfs(&mut disk, BIG_BLOCKS as u32).unwrap();
    // Another system left the count "unknown".
    let mut fi = [0u8; 512];
    disk.read_block(2048 + 1, &mut fi).unwrap();
    fi[488..492].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    disk.write_block(2048 + 1, &fi).unwrap();
    let mut v = Volume::mount(disk).unwrap();
    let scanned = v.free_clusters().unwrap();
    let mut v = Volume::mount(v.into_device()).unwrap();
    assert_eq!(
        v.free_clusters().unwrap(),
        scanned,
        "the repaired count is read back, not rescanned"
    );
}

#[test]
fn a_very_big_device_gets_exfat_and_any_size_can_ask_for_it() {
    // 40 GiB: exFAT by size, 128 KiB clusters.
    let blocks = 40u32 * 2 * 1024 * 1024;
    let mut d = SparseDisk::new(blocks as usize);
    assert_eq!(mkfs(&mut d, blocks).unwrap(), Kind::ExFat);
    let mut v = Volume::mount(d).unwrap();
    assert_eq!(v.kind(), Kind::ExFat);
    assert_eq!(v.cluster_bytes(), 128 * 1024);
    assert_eq!(v.label(), "THYRAOS");
    assert!(v.total_data_clusters() > 300_000);
    assert_eq!(v.free_clusters().unwrap(), v.count_free_clusters().unwrap());
    assert!(
        v.total_data_clusters() - v.free_clusters().unwrap() <= 4,
        "bitmap, table, root"
    );
    // The 4 MiB NOR shape asked to be exFAT: 32 KiB clusters, few of them.
    let mut d = SparseDisk::new(BLOCKS);
    assert_eq!(
        crate::mkfs::mkfs_as(&mut d, BLOCKS as u32, Kind::ExFat).unwrap(),
        Kind::ExFat
    );
    let mut v = Volume::mount(d).unwrap();
    assert_eq!(v.kind(), Kind::ExFat);
    put(&mut v, "/small.txt", b"on a tiny exfat");
    let mut v = Volume::mount(v.into_device()).unwrap();
    assert_eq!(read_all(&mut v, "/small.txt"), b"on a tiny exfat");
}

#[test]
fn an_exfat_volume_we_format_takes_files_through_a_remount() {
    let blocks = 8u32 * 2 * 1024 * 1024; // 8 GiB
    let mut d = SparseDisk::new(blocks as usize);
    crate::mkfs::mkfs_as(&mut d, blocks, Kind::ExFat).unwrap();
    let mut v = Volume::mount(d).unwrap();
    let data = pattern(3 * 32 * 1024 + 17);
    put(&mut v, "/blob.bin", &data);
    v.mkdir("/dir").unwrap();
    put(&mut v, "/dir/nested name.txt", b"nested");
    let free = v.free_clusters().unwrap();
    let mut v = Volume::mount(v.into_device()).unwrap();
    assert_eq!(read_all(&mut v, "/blob.bin"), data);
    assert_eq!(read_all(&mut v, "/DIR/Nested Name.TXT"), b"nested");
    assert_eq!(v.free_clusters().unwrap(), free);
    assert_eq!(v.count_free_clusters().unwrap(), free);
}

/// `cargo test -p thyra-fs dump_image_exfat -- --ignored` writes a
/// sparse 8 GiB exFAT image for hdiutil and fsck_exfat.
#[test]
#[ignore]
fn dump_image_exfat() {
    use std::io::{Seek, SeekFrom, Write};
    let blocks = 8u32 * 2 * 1024 * 1024;
    let mut d = SparseDisk::new(blocks as usize);
    crate::mkfs::mkfs_as(&mut d, blocks, Kind::ExFat).unwrap();
    let mut v = Volume::mount(d).unwrap();
    put(
        &mut v,
        "/readme.txt",
        b"written by thyra-fs on exFAT it formatted\n",
    );
    v.mkdir("/docs").unwrap();
    put(&mut v, "/docs/nested-long-name-file.txt", b"nested\n");
    put(&mut v, "/pattern.bin", &pattern(100_000));
    let mut f = std::fs::File::create("../../../target/thyra-fs-exfat.img").unwrap();
    f.set_len(blocks as u64 * 512).unwrap();
    let dev = v.into_device();
    let mut lbas: Vec<&u32> = dev.written.keys().collect();
    lbas.sort();
    for lba in lbas {
        f.seek(SeekFrom::Start(*lba as u64 * 512)).unwrap();
        f.write_all(&dev.written[lba]).unwrap();
    }
}

#[test]
fn the_fat16_and_fat32_split_sits_at_two_gib() {
    // Just under: 32 KiB clusters keep FAT16 under its roof.
    let under = 2048 + 65_524 * 64;
    let mut d = SparseDisk::new(under);
    assert_eq!(mkfs(&mut d, under as u32).unwrap(), Kind::Fat16);
    let mut v = Volume::mount(d).unwrap();
    assert_eq!(v.cluster_bytes(), 32 * 1024);
    // Just over: FAT32 with 4 KiB clusters.
    let over = under + 64;
    let mut d = SparseDisk::new(over);
    assert_eq!(mkfs(&mut d, over as u32).unwrap(), Kind::Fat32);
    let mut v2 = Volume::mount(d).unwrap();
    assert_eq!(v2.cluster_bytes(), 4096);
    assert!(
        v2.total_data_clusters() >= 65_525,
        "enough clusters to BE FAT32"
    );
    let _ = (v.free_clusters().unwrap(), v2.free_clusters().unwrap());
}

#[test]
fn write_read_roundtrip_multicluster() {
    let mut v = fresh_volume();
    let data = pattern(10_000);
    put(&mut v, "/pattern.bin", &data);
    let mut v = remount(v);
    assert_eq!(
        names(&mut v, "/"),
        vec![("pattern.bin".to_string(), false, 10_000)]
    );
    assert_eq!(read_all(&mut v, "/pattern.bin"), data);
}

#[test]
fn overwrite_replaces_and_frees() {
    let mut v = fresh_volume();
    put(&mut v, "/f.bin", &pattern(30_000));
    let free_after_big = v.free_clusters().unwrap();
    put(&mut v, "/f.bin", b"tiny");
    let mut v = remount(v);
    assert_eq!(read_all(&mut v, "/f.bin"), b"tiny");
    assert!(v.free_clusters().unwrap() > free_after_big);
    // Exactly one entry: the rewrite reused the slot.
    assert_eq!(names(&mut v, "/").len(), 1);
}

#[test]
fn long_names_roundtrip() {
    let mut v = fresh_volume();
    put(&mut v, "/a-decidedly-long-file-name.text", b"lfn payload");
    let mut v = remount(v);
    let ls = names(&mut v, "/");
    assert_eq!(ls.len(), 1);
    assert_eq!(ls[0].0, "a-decidedly-long-file-name.text");
    assert_eq!(
        read_all(&mut v, "/a-decidedly-long-file-name.text"),
        b"lfn payload"
    );
    // The generated 8.3 alias resolves too.
    assert_eq!(read_all(&mut v, "/ADECID~1.TEX"), b"lfn payload");
}

#[test]
fn alias_collisions_get_distinct_tails() {
    let mut v = fresh_volume();
    put(&mut v, "/collision-one.txt", b"1");
    put(&mut v, "/collision-two.txt", b"2");
    let mut v = remount(v);
    assert_eq!(read_all(&mut v, "/COLLIS~1.TXT"), b"1");
    assert_eq!(read_all(&mut v, "/COLLIS~2.TXT"), b"2");
}

#[test]
fn remove_frees_space_and_entry() {
    let mut v = fresh_volume();
    let empty = v.free_clusters().unwrap();
    put(&mut v, "/doomed.bin", &pattern(5000));
    put(&mut v, "/keeper.txt", b"stay");
    v.remove("/doomed.bin").unwrap();
    let mut v = remount(v);
    assert_eq!(v.read_with("/doomed.bin", |_| true), Err(FsError::NotFound));
    assert_eq!(read_all(&mut v, "/keeper.txt"), b"stay");
    assert_eq!(v.free_clusters().unwrap(), empty - 1); // keeper's one cluster
}

#[test]
fn rename_and_move_into_dir() {
    let mut v = fresh_volume();
    v.mkdir("/sub").unwrap();
    put(&mut v, "/orig.bin", &pattern(3000));
    v.rename("/orig.bin", "/renamed.bin").unwrap();
    let mut v = remount(v);
    assert_eq!(v.read_with("/orig.bin", |_| true), Err(FsError::NotFound));
    assert_eq!(read_all(&mut v, "/renamed.bin"), pattern(3000));
    // Naming an existing directory moves the file into it.
    v.rename("/renamed.bin", "/sub").unwrap();
    let mut v = remount(v);
    assert_eq!(read_all(&mut v, "/sub/renamed.bin"), pattern(3000));
    // Replacing an existing destination file frees its chain.
    put(&mut v, "/other.bin", &pattern(2000));
    v.rename("/other.bin", "/sub/renamed.bin").unwrap();
    let mut v = remount(v);
    assert_eq!(read_all(&mut v, "/sub/renamed.bin"), pattern(2000));
}

#[test]
fn mkdir_rmdir() {
    let mut v = fresh_volume();
    let empty = v.free_clusters().unwrap();
    v.mkdir("/d").unwrap();
    put(&mut v, "/d/inner.txt", b"deep");
    let mut v = remount(v);
    assert_eq!(read_all(&mut v, "/d/inner.txt"), b"deep");
    assert_eq!(v.rmdir("/d"), Err(FsError::NotEmpty));
    v.remove("/d/inner.txt").unwrap();
    v.rmdir("/d").unwrap();
    let mut v = remount(v);
    assert!(names(&mut v, "/").is_empty());
    assert_eq!(v.free_clusters().unwrap(), empty);
}

#[test]
fn write_all_roundtrips_through_a_remount() {
    let mut v = fresh_volume();
    let data = pattern(5000);
    assert_eq!(v.write_all("/blob.bin", &data).unwrap(), 5000);
    let mut v = remount(v);
    assert_eq!(read_all(&mut v, "/blob.bin"), data);
}

#[test]
fn copy_between_two_volumes_streams_the_whole_file() {
    let mut a = fresh_volume();
    let mut b = fresh_volume();
    let data = pattern(3 * 4096 + 77); // several clusters and a ragged tail
    put(&mut a, "/src.bin", &data);
    assert_eq!(
        b.copy_from(&mut a, "/src.bin", "/dst.bin").unwrap(),
        data.len() as u32
    );
    let mut b = remount(b);
    assert_eq!(read_all(&mut b, "/dst.bin"), data);
    assert_eq!(
        read_all(&mut a, "/src.bin"),
        data,
        "the source is untouched"
    );
    assert!(matches!(
        b.copy_from(&mut a, "/missing", "/x").unwrap_err(),
        FsError::NotFound
    ));
}

#[test]
fn copy_within_volume() {
    let mut v = fresh_volume();
    let data = pattern(7000);
    put(&mut v, "/src.bin", &data);
    assert_eq!(v.copy("/src.bin", "/dst.bin").unwrap(), 7000);
    let mut v = remount(v);
    assert_eq!(read_all(&mut v, "/dst.bin"), data);
    assert_eq!(read_all(&mut v, "/src.bin"), data);
}

#[test]
fn subdirectory_growth_extends_the_chain() {
    // A 512-byte cluster holds 16 entries ('.', '..' + 14); long
    // names take several slots each, so 30 files force extensions.
    let mut v = fresh_volume();
    v.mkdir("/many").unwrap();
    for i in 0..30 {
        let name = format!("/many/quite-a-long-file-name-{i:02}.dat");
        put(&mut v, &name, format!("payload {i}").as_bytes());
    }
    let mut v = remount(v);
    // A listing shows the 30 real entries; FAT's own '.' and '..' are
    // bookkeeping and are not reported.
    assert_eq!(names(&mut v, "/many").len(), 30);
    for i in 0..30 {
        let name = format!("/many/quite-a-long-file-name-{i:02}.dat");
        assert_eq!(read_all(&mut v, &name), format!("payload {i}").as_bytes());
    }
}

#[test]
fn crash_between_create_and_finish_leaves_empty_file() {
    let mut v = fresh_volume();
    let mut w = v.create("/half.bin").unwrap();
    w.write(&mut v, &pattern(2000)).unwrap();
    drop(w); // no finish: the "crash"
    let mut v = remount(v);
    assert_eq!(read_all(&mut v, "/half.bin"), b"");
}

#[test]
fn cyclic_dir_chain_errors_instead_of_hanging() {
    let mut v = fresh_volume();
    v.mkdir("/d").unwrap();
    // Fill the directory past one cluster with single-slot 8.3 names,
    // so the walk actually follows the chain instead of stopping at a
    // zeroed end-of-directory marker.
    for i in 0..30 {
        put(&mut v, &format!("/d/f{i:02}.txt"), b"x");
    }
    // The directory starts at cluster 2 (mkdir's allocation on a
    // fresh volume); loop its second cluster back to its first.
    let Volume::Fat(fv) = &mut v else {
        panic!("a FAT volume")
    };
    let second = fv.next_cluster(2).unwrap().unwrap();
    fv.fat_set(second, 2).unwrap();
    assert_eq!(v.list("/d", |_| ()), Err(FsError::Corrupt));
    assert!(matches!(v.create("/d/zz.txt"), Err(FsError::Corrupt)));
}

#[test]
fn df_accounting_matches_usage() {
    let mut v = fresh_volume();
    let before = v.free_clusters().unwrap();
    put(&mut v, "/x.bin", &pattern(5 * 512));
    assert_eq!(v.free_clusters().unwrap(), before - 5);
    v.remove("/x.bin").unwrap();
    assert_eq!(v.free_clusters().unwrap(), before);
}

/// `cargo test -p thyra-fs dump_image -- --ignored` writes the image
/// out; `hdiutil attach -imagekey diskimage-class=CRawDiskImage
/// target/thyra-fs.img` then lets macOS judge the format and files.
#[test]
#[ignore]
fn dump_image() {
    let mut v = fresh_volume();
    put(&mut v, "/readme.txt", b"written by thyra-fs' FileWriter\n");
    v.mkdir("/docs").unwrap();
    put(&mut v, "/docs/nested-long-name-file.txt", b"nested\n");
    std::fs::write("../../../target/thyra-fs.img", &v.into_device().0).unwrap();
}

/// `cargo test -p thyra-fs dump_image_fat32 -- --ignored` writes a
/// sparse 4 GiB FAT32 image (only the touched sectors take disk) for
/// `hdiutil attach -imagekey diskimage-class=CRawDiskImage
/// target/thyra-fs32.img`, so macOS judges the FAT32 format.
#[test]
#[ignore]
fn dump_image_fat32() {
    use std::io::{Seek, SeekFrom, Write};
    const BLOCKS: usize = 8_388_608; // 4 GiB
    let mut disk = SparseDisk::new(BLOCKS);
    mkfs(&mut disk, BLOCKS as u32).unwrap();
    let mut v = Volume::mount(disk).unwrap();
    put(
        &mut v,
        "/readme.txt",
        b"written by thyra-fs' FileWriter on FAT32\n",
    );
    v.mkdir("/docs").unwrap();
    put(&mut v, "/docs/nested-long-name-file.txt", b"nested\n");
    let mut f = std::fs::File::create("../../../target/thyra-fs32.img").unwrap();
    f.set_len(BLOCKS as u64 * 512).unwrap();
    let dev = v.into_device();
    let mut lbas: Vec<&u32> = dev.written.keys().collect();
    lbas.sort();
    for lba in lbas {
        f.seek(SeekFrom::Start(*lba as u64 * 512)).unwrap();
        f.write_all(&dev.written[lba]).unwrap();
    }
}

/// Mount any image named in THYRA_FS_IMG (e.g. one written by
/// newfs_msdos) and list the root, proving the reader against foreign
/// formatters.
#[test]
#[ignore]
fn read_external_image() {
    let path = std::env::var("THYRA_FS_IMG").expect("set THYRA_FS_IMG");
    let img = std::fs::read(path).unwrap();
    let mut v = Volume::mount(RamDisk(img)).unwrap();
    v.list("/", |e| println!("{} {} {}", e.name(), e.is_dir, e.size))
        .unwrap();
}
