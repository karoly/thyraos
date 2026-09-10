//! Host tests for the mounted-volume namespace: RAM-backed registry
//! devices, formatted through the same `RegistryDisk` the boards use.

use crate::mounts::At;
use crate::mounts::{mounts, MountError, Mounts, RegistryFlash, Vol};
use crate::RegistryDisk;
use core::cell::UnsafeCell;
use std::sync::{Mutex, MutexGuard, Once};
use std::vec::Vec;
use thyra_hal::{BlockDevice, BusError, NoDevice};
use thyra_kernel::dev::{self, LazyBlock};

const BLOCKS: usize = 8192; // the fs crate's own test shape: 4 MiB, 1-sector clusters

struct Ram(UnsafeCell<[u8; BLOCKS * 512]>);
// SAFETY: reached only through one LazyBlock, which serialises access.
unsafe impl Sync for Ram {}

static RAM0: Ram = Ram(UnsafeCell::new([0; BLOCKS * 512]));
static RAM1: Ram = Ram(UnsafeCell::new([0; BLOCKS * 512]));

struct RamDev(&'static Ram);

impl BlockDevice for RamDev {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError> {
        let off = lba as usize * 512;
        // SAFETY: see `Ram`.
        let ram = unsafe { &*self.0 .0.get() };
        buf.copy_from_slice(&ram[off..off + 512]);
        Ok(())
    }
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError> {
        let off = lba as usize * 512;
        // SAFETY: see `Ram`.
        let ram = unsafe { &mut *self.0 .0.get() };
        ram[off..off + 512].copy_from_slice(buf);
        Ok(())
    }
    fn blocks(&mut self) -> u32 {
        BLOCKS as u32
    }
}

fn up0() -> Result<RamDev, NoDevice> {
    Ok(RamDev(&RAM0))
}
fn up1() -> Result<RamDev, NoDevice> {
    Ok(RamDev(&RAM1))
}
fn up_none() -> Result<RamDev, NoDevice> {
    Err(NoDevice)
}

static DISK0: LazyBlock<RamDev, NoDevice> = LazyBlock::new(up0);
static DISK1: LazyBlock<RamDev, NoDevice> = LazyBlock::new(up1);
static ABSENT: LazyBlock<RamDev, NoDevice> = LazyBlock::new(up_none);

static DEV0: dev::Device =
    dev::Device { name: "ram0", class: dev::Class::Block, info: "RAM disk 0", node: None, block: Some(&DISK0), flash: None, reserved: 0, status: None };
static DEV1: dev::Device =
    dev::Device { name: "ram1", class: dev::Class::Block, info: "RAM disk 1", node: None, block: Some(&DISK1), flash: None, reserved: 0, status: None };
static DEV2: dev::Device =
    dev::Device { name: "ram2", class: dev::Class::Block, info: "never answers", node: None, block: Some(&ABSENT), flash: None, reserved: 0, status: None };
static CONSOLE: dev::Device =
    dev::Device { name: "con", class: dev::Class::Console, info: "not storage", node: None, block: None, flash: None, reserved: 0, status: None };

// A NOR-shaped RAM device: 64 erase blocks of 4 KiB, erase-before-write,
// registered as both a block and a flash device the way the boards'
// NOR parts are.
const FBLOCKS: usize = 64;
const FBS: usize = 4096;
static NOR: Ram = Ram(UnsafeCell::new([0; BLOCKS * 512]));

struct NorDev;

impl NorDev {
    fn mem(&self) -> &'static mut [u8] {
        // SAFETY: see `Ram`.
        let all: &'static mut [u8; BLOCKS * 512] = unsafe { &mut *NOR.0.get() };
        &mut all[..FBLOCKS * FBS]
    }
}

impl BlockDevice for NorDev {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError> {
        let off = lba as usize * 512;
        buf.copy_from_slice(&self.mem()[off..off + 512]);
        Ok(())
    }
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError> {
        let off = lba as usize * 512;
        self.mem()[off..off + 512].copy_from_slice(buf);
        Ok(())
    }
    fn blocks(&mut self) -> u32 {
        (FBLOCKS * FBS / 512) as u32
    }
}

impl thyra_hal::Flash for NorDev {
    fn block_size(&self) -> u32 {
        FBS as u32
    }
    fn block_count(&self) -> u32 {
        FBLOCKS as u32
    }
    fn read(&mut self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), BusError> {
        let start = block as usize * FBS + off as usize;
        buf.copy_from_slice(&self.mem()[start..start + buf.len()]);
        Ok(())
    }
    fn program(&mut self, block: u32, off: u32, data: &[u8]) -> Result<(), BusError> {
        let start = block as usize * FBS + off as usize;
        for (cell, byte) in self.mem()[start..start + data.len()].iter_mut().zip(data) {
            assert_eq!(*cell & byte, *byte, "programming a bit from 0 to 1");
            *cell = byte & *cell;
        }
        Ok(())
    }
    fn erase(&mut self, block: u32) -> Result<(), BusError> {
        let start = block as usize * FBS;
        self.mem()[start..start + FBS].fill(0xff);
        Ok(())
    }
}

fn up_nor() -> Result<NorDev, NoDevice> {
    Ok(NorDev)
}

static NORDEV: LazyBlock<NorDev, NoDevice> = LazyBlock::new(up_nor);
static FLASH0: dev::Device = dev::Device {
    name: "flash0",
    class: dev::Class::Block,
    info: "RAM NOR",
    node: None,
    block: Some(&NORDEV),
    flash: Some(&NORDEV),
    reserved: 0,
    status: None,
};

static LOCK: Mutex<()> = Mutex::new(());
static FORMAT: Once = Once::new();

/// Serialise, register and format once, start with nothing mounted.
fn harness() -> MutexGuard<'static, ()> {
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    FORMAT.call_once(|| {
        for d in [&DEV0, &DEV1, &DEV2, &CONSOLE, &FLASH0] {
            dev::register(d);
        }
        let flash: &'static dyn dev::Flash = &NORDEV;
        let bufs = crate::mounts::format_buffers().expect("a free mount slot for the format");
        thyra_lfs::mkfs::mkfs(RegistryFlash(flash), bufs).expect("format flash");
        for d in [&DISK0, &DISK1] {
            let block: &'static dyn dev::Block = d;
            thyra_fs::mkfs::mkfs(&mut RegistryDisk(block), BLOCKS as u32).expect("format");
        }
    });
    mounts().unmount_all();
    g
}

fn names() -> Vec<std::string::String> {
    mounts().names().map(std::string::String::from).collect()
}

fn read_all(path: &str) -> Vec<u8> {
    let mut out = Vec::new();
    mounts()
        .with(path, |vol, inner| {
            vol.read_with(inner, |chunk| {
                out.extend_from_slice(chunk);
                true
            })
        })
        .expect("mounted")
        .expect("readable");
    out
}

#[test]
fn a_block_device_mounts_under_its_registry_name() {
    let _h = harness();
    {
        let mut m = mounts();
        let vol = m.mount(&DEV0, At::Mnt).expect("mount");
        assert_eq!(vol.kind(), thyra_fs::Kind::Fat16);
    }
    assert_eq!(names(), ["ram0"]);
}

#[test]
fn mount_refuses_what_it_cannot_take() {
    let _h = harness();
    let mut m = mounts();
    assert!(matches!(m.mount(&CONSOLE, At::Mnt), Err(MountError::NotABlockDevice)));
    m.mount(&DEV0, At::Mnt).expect("first");
    assert!(matches!(m.mount(&DEV0, At::Mnt), Err(MountError::AlreadyMounted)));
    m.mount(&DEV1, At::Mnt).expect("second");
    // The ceiling is asked for rather than assumed, so raising it for
    // a board that needs it does not silently make this test vacuous.
    for (i, d) in [&FLASH0].into_iter().enumerate() {
        if 2 + i < Mounts::capacity() {
            m.mount(d, At::Mnt).expect("filling to the ceiling");
        }
    }
    assert!(
        matches!(m.mount(&DEV2, At::Mnt), Err(MountError::TableFull)),
        "{} slots, all taken",
        Mounts::capacity()
    );
    m.unmount("ram1");
    assert!(matches!(m.mount(&DEV2, At::Mnt), Err(MountError::Fs(_))), "a device that never answers");
}

#[test]
fn with_splits_the_path_into_volume_and_inner() {
    let _h = harness();
    mounts().mount(&DEV0, At::Mnt).expect("mount");
    let inner = mounts().with("/mnt/ram0/a/b.txt", |_, inner| std::string::String::from(inner)).unwrap();
    assert_eq!(inner, "a/b.txt");
    let root = mounts().with("/mnt/ram0", |_, inner| inner.is_empty()).unwrap();
    assert!(root, "the volume root has an empty inner path");
    let no_volume = "no mounted volume holds that path (see `mount`)";
    assert_eq!(mounts().with("/mnt/nope/x", |_, _| ()).unwrap_err(), no_volume);
    // A reserved root is refused as what it is, not as a missing
    // mount: the two are different mistakes and deserve different
    // sentences.
    assert_eq!(
        mounts().with("/dev/ram0", |_, _| ()).unwrap_err(),
        "a namespace root, not a place on a volume"
    );
    // With no root mounted an ordinary absolute path is nobody's.
    assert_eq!(mounts().with("/etc/hosts", |_, _| ()).unwrap_err(), no_volume);
}

/// The root volume answers for everything the four reserved names do
/// not, and cannot be talked into answering for those.
#[test]
fn a_root_volume_answers_for_paths_outside_the_reserved_names() {
    let _h = harness();
    mounts().mount(&DEV0, At::Root).expect("mount at root");

    let (name, inner) = crate::mounts::split("/etc/hosts").expect("root holds it");
    assert!(name.is_root());
    assert_eq!(inner, "etc/hosts");

    // The volume's own top level, and the volume itself.
    let (_, inner) = crate::mounts::split("/hello").expect("root holds it");
    assert_eq!(inner, "hello");
    let (_, inner) = crate::mounts::split("/").expect("root itself");
    assert_eq!(inner, "");

    // Reserved even with a root mounted: this is the whole point, since
    // a root that could answer for /dev would shadow the listing you
    // reach for when a mount has gone wrong.
    for p in ["/dev", "/sys", "/mnt", "/rom", "/dev/ram0", "/sys/soc"] {
        assert!(crate::mounts::split(p).is_none(), "{p} must not resolve to a volume");
        assert_eq!(
            mounts().with(p, |_, _| ()).unwrap_err(),
            "a namespace root, not a place on a volume",
            "{p}"
        );
    }

    // A name that merely starts like a reserved one is not reserved.
    let (_, inner) = crate::mounts::split("/development/notes").expect("not /dev");
    assert_eq!(inner, "development/notes");

    // Writing through the root volume works, and reads back.
    mounts().with("/rootdir", |v, i| v.mkdir(i)).unwrap().unwrap();
    mounts().with("/rootdir/hosts", |v, i| v.write_all(i, b"127.0.0.1")).unwrap().unwrap();
    let back = mounts()
        .with("/rootdir/hosts", |v, i| {
            let mut got = std::vec::Vec::new();
            v.read_with(i, |c| {
                got.extend_from_slice(c);
                true
            })
            .map(|_| got)
        })
        .unwrap()
        .unwrap();
    assert_eq!(back, b"127.0.0.1");
}

/// `/` lists the four reserved names over the root volume's own
/// entries, and completion offers both.
#[test]
fn the_root_listing_and_completion_show_the_reserved_names_over_the_volume() {
    let _h = harness();
    mounts().mount(&DEV0, At::Root).expect("mount at root");
    // Names of this test's own, because the disk under DEV0 is a
    // static that outlives any one test: two tests writing the same
    // path is an ordering bug waiting for a busy machine.
    mounts().with("/lsdir", |v, i| v.mkdir(i)).unwrap().unwrap();
    mounts().with("/lsfile", |v, i| v.write_all(i, b"x")).unwrap().unwrap();

    // `/` is a directory, and so is a directory on the root volume.
    assert_eq!(crate::check_dir("/"), Ok(()));
    assert_eq!(crate::check_dir("/lsdir"), Ok(()));
    assert_eq!(crate::check_dir("/nope"), Err("no such directory"));
    assert_eq!(crate::check_dir("/lsfile"), Err("not a directory"));
    // The reserved names stay what they are.
    for p in ["/dev", "/sys", "/mnt", "/rom"] {
        assert_eq!(crate::check_dir(p), Ok(()), "{p}");
    }

    let mut got = std::vec::Vec::new();
    crate::complete_path("ls", "/", &mut |c| got.push(std::string::String::from(c)));
    for want in ["/dev/", "/sys/", "/mnt/", "/rom/", "/lsdir/", "/lsfile"] {
        assert!(got.iter().any(|g| g == want), "completing / should offer {want}, got {got:?}");
    }
}

/// One device, one place: a root mount is not also an `/mnt` mount.
#[test]
fn a_device_mounted_at_root_is_not_mounted_again_under_mnt() {
    let _h = harness();
    mounts().mount(&DEV0, At::Root).expect("mount at root");
    assert!(matches!(mounts().mount(&DEV0, At::Mnt), Err(MountError::AlreadyMounted)));
    // And its own name is free again once it is not there.
    assert!(crate::mounts::split("/mnt/ram0/x").is_none());
}

#[test]
fn files_written_through_one_path_read_back_through_it() {
    let _h = harness();
    mounts().mount(&DEV0, At::Mnt).expect("mount");
    let n = mounts()
        .with("/mnt/ram0/hello.txt", |vol, inner| vol.write_all(inner, b"hello, volume"))
        .unwrap()
        .unwrap();
    assert_eq!(n, 13);
    assert_eq!(read_all("/mnt/ram0/hello.txt"), b"hello, volume");
    mounts().with("/mnt/ram0/hello.txt", |vol, inner| vol.remove(inner)).unwrap().unwrap();
}

#[test]
fn with_two_borrows_two_distinct_volumes_and_names_a_missing_one() {
    let _h = harness();
    mounts().mount(&DEV0, At::Mnt).expect("mount 0");
    assert_eq!(
        mounts().with_two("/mnt/ram0/a", "/mnt/ram1/b", |_, _, _, _| ()).unwrap_err(),
        "destination is not on a mounted volume (see `mount`)"
    );
    mounts().mount(&DEV1, At::Mnt).expect("mount 1");
    assert_eq!(
        mounts().with_two("/mnt/ram0/a", "/mnt/ram0/b", |_, _, _, _| ()).unwrap_err(),
        "source and destination are on the same volume"
    );
    mounts().with("/mnt/ram0/x.bin", |vol, inner| vol.write_all(inner, &[7u8; 3000])).unwrap().unwrap();
    let copied = mounts()
        .with_two("/mnt/ram0/x.bin", "/mnt/ram1/y.bin", |s, si, d, di| d.copy_from(s, si, di))
        .unwrap()
        .unwrap();
    assert_eq!(copied, 3000);
    assert_eq!(read_all("/mnt/ram1/y.bin"), [7u8; 3000]);
    // Either order of the two slots works.
    mounts()
        .with_two("/mnt/ram1/y.bin", "/mnt/ram0/z.bin", |s, si, d, di| d.copy_from(s, si, di))
        .unwrap()
        .unwrap();
    assert_eq!(read_all("/mnt/ram0/z.bin"), [7u8; 3000]);
    for p in ["/mnt/ram0/x.bin", "/mnt/ram0/z.bin", "/mnt/ram1/y.bin"] {
        mounts().with(p, |vol, inner| vol.remove(inner)).unwrap().unwrap();
    }
}

#[test]
fn unmount_forgets_one_and_unmount_all_forgets_everything() {
    let _h = harness();
    mounts().mount(&DEV0, At::Mnt).expect("mount 0");
    mounts().mount(&DEV1, At::Mnt).expect("mount 1");
    assert!(mounts().unmount("ram0"));
    assert!(!mounts().unmount("ram0"), "already gone");
    assert_eq!(names(), ["ram1"]);
    mounts().unmount_all();
    assert!(names().is_empty());
}

#[test]
fn split_is_the_one_definition_of_an_mnt_path() {
    // It resolves against the table now, so this test needs the
    // harness's exclusive hold on it like every other.
    let _h = harness();
    // A path resolves against the table now, so a volume has to be
    // mounted for one to split.
    {
        let mut t = mounts();
        t.mount(&DEV0, At::Mnt).expect("mount");
    }
    let (name, inner) = crate::mounts::split("/mnt/ram0/docs/a.txt").expect("under its mount");
    assert_eq!((name.as_str(), inner), ("ram0", "docs/a.txt"));
    let (name, inner) = crate::mounts::split("/mnt/ram0").expect("the mount itself");
    assert_eq!((name.as_str(), inner), ("ram0", ""));
    // The reserved roots are never a volume's, and with no root
    // mounted nothing else resolves either.
    assert!(crate::mounts::split("/dev/ram0").is_none());
    assert!(crate::mounts::split("/etc/hosts").is_none());
    mounts().unmount_all();
}

#[test]
fn a_flash_device_mounts_as_littlefs_and_copies_both_ways_with_fat() {
    let _h = harness();
    {
        let mut m = mounts();
        let vol = m.mount(&FLASH0, At::Mnt).expect("mount flash");
        assert!(matches!(vol, Vol::Flash(_)));
        assert_eq!(vol.kind(), thyra_fs::Kind::LittleFs);
        assert_eq!(vol.cluster_bytes(), FBS as u32);
        assert_eq!(vol.total_data_clusters(), FBLOCKS as u32);
        assert_eq!(vol.free_clusters().unwrap(), FBLOCKS as u32 - 2);
    }
    mounts().mount(&DEV0, At::Mnt).expect("mount fat");
    mounts().with("/mnt/flash0/dir", |vol, inner| vol.mkdir(inner)).unwrap().unwrap();
    let payload: Vec<u8> = (0..20_000u32).map(|i| (i * 7 % 251) as u8).collect();
    mounts().with("/mnt/flash0/dir/a.bin", |vol, inner| vol.write_all(inner, &payload)).unwrap().unwrap();
    assert_eq!(read_all("/mnt/flash0/dir/a.bin"), payload);
    // littlefs to FAT and back, through the one copy path the commands use.
    mounts()
        .with_two("/mnt/flash0/dir/a.bin", "/mnt/ram0/a.bin", |s, si, d, di| d.copy_from(s, si, di))
        .unwrap()
        .unwrap();
    assert_eq!(read_all("/mnt/ram0/a.bin"), payload);
    mounts()
        .with_two("/mnt/ram0/a.bin", "/mnt/flash0/back.bin", |s, si, d, di| d.copy_from(s, si, di))
        .unwrap()
        .unwrap();
    assert_eq!(read_all("/mnt/flash0/back.bin"), payload);
    mounts().with("/mnt/flash0/back.bin", |vol, inner| vol.rename(inner, "dir/moved.bin")).unwrap().unwrap();
    let mut listed = Vec::new();
    mounts()
        .with("/mnt/flash0/dir", |vol, inner| vol.list(inner, |e| listed.push(std::string::String::from(e.name()))))
        .unwrap()
        .unwrap();
    listed.sort();
    assert_eq!(listed, ["a.bin", "moved.bin"]);
    // A remount finds the same files: the log on "flash" is the truth.
    mounts().unmount_all();
    mounts().mount(&FLASH0, At::Mnt).expect("remount");
    mounts().mount(&DEV0, At::Mnt).expect("remount fat");
    assert_eq!(read_all("/mnt/flash0/dir/moved.bin"), payload);
    for p in ["/mnt/flash0/dir/a.bin", "/mnt/flash0/dir/moved.bin", "/mnt/ram0/a.bin"] {
        mounts().with(p, |vol, inner| vol.remove(inner)).unwrap().unwrap();
    }
    mounts().with("/mnt/flash0/dir", |vol, inner| vol.rmdir(inner)).unwrap().unwrap();
    let free = mounts().with("/mnt/flash0", |vol, _| vol.free_clusters().unwrap()).unwrap();
    assert_eq!(free, FBLOCKS as u32 - 2, "everything came back");
}

/// Build the same small tree everywhere the walk tests need one:
///
/// ```text
/// <root>/a.txt          "aaa"
/// <root>/sub/b.txt      "bbbb"
/// <root>/sub/deep/c.txt "ccccc"
/// ```
/// Empty a mounted volume. The test disks are formatted once and keep
/// whatever the previous test wrote, so a walk test that asserts on a
/// whole volume has to start from a known-empty one.
fn wipe(volume: &str) {
    loop {
        let mut first = None;
        mounts()
            .with(volume, |vol, inner| {
                vol.list(inner, |e| {
                    if first.is_none() {
                        first = Some(std::string::String::from(e.name()));
                    }
                })
            })
            .unwrap()
            .unwrap();
        let Some(name) = first else { return };
        mounts()
            .with(volume, |vol, _| crate::tree::remove_tree(vol, &name))
            .unwrap()
            .unwrap();
    }
}

fn make_tree(root: &str) {
    let mkdir = |p: &str| mounts().with(p, |vol, inner| vol.mkdir(inner)).unwrap().unwrap();
    let write = |p: &str, d: &[u8]| {
        mounts().with(p, |vol, inner| vol.write_all(inner, d)).unwrap().unwrap();
    };
    mkdir(root);
    write(&std::format!("{root}/a.txt"), b"aaa");
    mkdir(&std::format!("{root}/sub"));
    write(&std::format!("{root}/sub/b.txt"), b"bbbb");
    mkdir(&std::format!("{root}/sub/deep"));
    write(&std::format!("{root}/sub/deep/c.txt"), b"ccccc");
}

/// Every path under `root`, depth first and sorted, directories marked
/// with a trailing slash. Written the obvious recursive way, which the
/// walk under test deliberately is not.
fn tree_paths(root: &str) -> Vec<std::string::String> {
    let mut out = Vec::new();
    let mut here = Vec::new();
    mounts()
        .with(root, |vol, inner| {
            vol.list(inner, |e| here.push((std::string::String::from(e.name()), e.is_dir)))
        })
        .unwrap()
        .unwrap();
    for (name, is_dir) in here {
        let child = std::format!("{root}/{name}");
        if is_dir {
            out.push(std::format!("{name}/"));
            for deeper in tree_paths(&child) {
                out.push(std::format!("{name}/{deeper}"));
            }
        } else {
            out.push(name);
        }
    }
    out.sort();
    out
}

#[test]
fn a_tree_copies_within_one_volume() {
    let _h = harness();
    mounts().mount(&DEV0, At::Mnt).expect("mount");
    wipe("/mnt/ram0");
    make_tree("/mnt/ram0/src");

    let n = mounts()
        .with("/mnt/ram0", |vol, _| {
            crate::tree::copy_tree(&mut crate::tree::Tree::Same(vol), "src", "dst")
        })
        .unwrap()
        .unwrap();
    assert_eq!((n.files, n.dirs, n.bytes), (3, 3, 12), "three files, src/sub/deep, 3+4+5 bytes");

    assert_eq!(tree_paths("/mnt/ram0/dst"), tree_paths("/mnt/ram0/src"));
    assert_eq!(read_all("/mnt/ram0/dst/sub/deep/c.txt"), b"ccccc");
    wipe("/mnt/ram0");
}

#[test]
fn a_tree_copies_across_volumes() {
    let _h = harness();
    mounts().mount(&DEV0, At::Mnt).expect("mount 0");
    mounts().mount(&DEV1, At::Mnt).expect("mount 1");
    wipe("/mnt/ram0");
    wipe("/mnt/ram1");
    make_tree("/mnt/ram0/src");

    let n = mounts()
        .with_two("/mnt/ram0", "/mnt/ram1", |s, _, d, _| {
            crate::tree::copy_tree(&mut crate::tree::Tree::Cross { src: s, dst: d }, "src", "copy")
        })
        .unwrap()
        .unwrap();
    assert_eq!((n.files, n.dirs), (3, 3));
    assert_eq!(tree_paths("/mnt/ram1/copy"), tree_paths("/mnt/ram0/src"));
    assert_eq!(read_all("/mnt/ram1/copy/sub/b.txt"), b"bbbb");
    wipe("/mnt/ram0");
    wipe("/mnt/ram1");
}

#[test]
fn removing_a_tree_takes_every_level_with_it() {
    let _h = harness();
    mounts().mount(&DEV0, At::Mnt).expect("mount");
    wipe("/mnt/ram0");
    let free_before = mounts().with("/mnt/ram0", |vol, _| vol.free_clusters().unwrap()).unwrap();
    make_tree("/mnt/ram0/src");

    let n = mounts()
        .with("/mnt/ram0", |vol, _| crate::tree::remove_tree(vol, "src"))
        .unwrap()
        .unwrap();
    assert_eq!((n.files, n.dirs), (3, 3), "src, sub and deep all went");
    assert!(tree_paths("/mnt/ram0").is_empty(), "nothing left behind");
    let free_after = mounts().with("/mnt/ram0", |vol, _| vol.free_clusters().unwrap()).unwrap();
    assert_eq!(free_after, free_before, "every cluster came back");
}

#[test]
fn removing_a_plain_file_needs_no_walk() {
    let _h = harness();
    mounts().mount(&DEV0, At::Mnt).expect("mount");
    wipe("/mnt/ram0");
    mounts().with("/mnt/ram0/one.txt", |vol, inner| vol.write_all(inner, b"x")).unwrap().unwrap();
    let n = mounts()
        .with("/mnt/ram0", |vol, _| crate::tree::remove_tree(vol, "one.txt"))
        .unwrap()
        .unwrap();
    assert_eq!((n.files, n.dirs), (1, 0));
}

#[test]
fn a_copy_into_its_own_subtree_is_refused_before_it_starts() {
    let _h = harness();
    mounts().mount(&DEV0, At::Mnt).expect("mount");
    wipe("/mnt/ram0");
    make_tree("/mnt/ram0/src");
    assert_eq!(
        crate::do_cp("/mnt/ram0/src", "/mnt/ram0/src/sub/inner", true).unwrap_err(),
        "destination is inside the source"
    );
    // The volume root contains everything, including any destination.
    assert_eq!(
        crate::do_cp("/mnt/ram0", "/mnt/ram0/anywhere", true).unwrap_err(),
        "destination is inside the source"
    );
    wipe("/mnt/ram0");
}

#[test]
fn a_tree_copies_from_fat_onto_littlefs() {
    let _h = harness();
    mounts().mount(&DEV0, At::Mnt).expect("mount fat");
    mounts().mount(&FLASH0, At::Mnt).expect("mount flash");
    wipe("/mnt/ram0");
    wipe("/mnt/flash0");
    make_tree("/mnt/ram0/src");

    let n = mounts()
        .with_two("/mnt/ram0", "/mnt/flash0", |s, _, d, _| {
            crate::tree::copy_tree(&mut crate::tree::Tree::Cross { src: s, dst: d }, "src", "onto")
        })
        .unwrap()
        .unwrap();
    assert_eq!((n.files, n.dirs, n.bytes), (3, 3, 12));
    assert_eq!(tree_paths("/mnt/flash0/onto"), tree_paths("/mnt/ram0/src"));
    assert_eq!(read_all("/mnt/flash0/onto/sub/deep/c.txt"), b"ccccc");

    // And back off it again, which is the same walk with the volumes
    // swapped and a different on-disk format at each end.
    let back = mounts()
        .with_two("/mnt/flash0", "/mnt/ram0", |s, _, d, _| {
            crate::tree::copy_tree(&mut crate::tree::Tree::Cross { src: s, dst: d }, "onto", "back")
        })
        .unwrap()
        .unwrap();
    assert_eq!((back.files, back.dirs), (3, 3));
    assert_eq!(tree_paths("/mnt/ram0/back"), tree_paths("/mnt/ram0/src"));
    wipe("/mnt/ram0");
    wipe("/mnt/flash0");
}

#[test]
fn the_recursive_flag_is_only_a_flag_when_it_stands_alone() {
    use crate::recursive_flag;
    assert_eq!(recursive_flag("-r a b"), (true, "a b"));
    assert_eq!(recursive_flag("-R a b"), (true, "a b"));
    assert_eq!(recursive_flag("  -r   a b  "), (true, "a b"));
    assert_eq!(recursive_flag("-r"), (true, ""));
    assert_eq!(recursive_flag("a b"), (false, "a b"));
    // A name that merely starts with the flag is a name.
    assert_eq!(recursive_flag("-rf a"), (false, "-rf a"));
    assert_eq!(recursive_flag("-report.txt b"), (false, "-report.txt b"));
}

#[test]
fn inside_knows_a_subtree_from_a_lookalike_sibling() {
    use crate::inside;
    assert!(inside("src", "src/sub"));
    assert!(inside("src", "src/a/b"));
    assert!(inside("SRC", "src/sub"), "paths here are case-insensitive");
    // The volume root holds everything, and nothing holds itself.
    assert!(inside("", "anything"));
    assert!(!inside("", ""));
    assert!(!inside("src", "src"));
    // "srcback" is not inside "src", however it sorts.
    assert!(!inside("src", "srcback"));
    assert!(!inside("src", "srcback/deep"));
    assert!(!inside("src/sub", "src"));
}
