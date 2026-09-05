//! Host tests for the mounted-volume namespace: RAM-backed registry
//! devices, formatted through the same `RegistryDisk` the boards use.

use crate::mounts::{mounts, MountError, Mounts};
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
    dev::Device { name: "ram0", class: dev::Class::Block, info: "RAM disk 0", block: Some(&DISK0) };
static DEV1: dev::Device =
    dev::Device { name: "ram1", class: dev::Class::Block, info: "RAM disk 1", block: Some(&DISK1) };
static DEV2: dev::Device =
    dev::Device { name: "ram2", class: dev::Class::Block, info: "never answers", block: Some(&ABSENT) };
static CONSOLE: dev::Device =
    dev::Device { name: "con", class: dev::Class::Console, info: "not storage", block: None };

static LOCK: Mutex<()> = Mutex::new(());
static FORMAT: Once = Once::new();

/// Serialise, register and format once, start with nothing mounted.
fn harness() -> MutexGuard<'static, ()> {
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    FORMAT.call_once(|| {
        for d in [&DEV0, &DEV1, &DEV2, &CONSOLE] {
            dev::register(d);
        }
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
        let vol = m.mount(&DEV0).expect("mount");
        assert_eq!(vol.kind(), thyra_fs::FatKind::Fat16);
    }
    assert_eq!(names(), ["ram0"]);
}

#[test]
fn mount_refuses_what_it_cannot_take() {
    let _h = harness();
    let mut m = mounts();
    assert!(matches!(m.mount(&CONSOLE), Err(MountError::NotABlockDevice)));
    m.mount(&DEV0).expect("first");
    assert!(matches!(m.mount(&DEV0), Err(MountError::AlreadyMounted)));
    m.mount(&DEV1).expect("second");
    assert!(matches!(m.mount(&DEV2), Err(MountError::TableFull)), "two slots, both taken");
    m.unmount("ram1");
    assert!(matches!(m.mount(&DEV2), Err(MountError::Fs(_))), "a device that never answers");
}

#[test]
fn with_splits_the_path_into_volume_and_inner() {
    let _h = harness();
    mounts().mount(&DEV0).expect("mount");
    let inner = mounts().with("/mnt/ram0/a/b.txt", |_, inner| std::string::String::from(inner)).unwrap();
    assert_eq!(inner, "a/b.txt");
    let root = mounts().with("/mnt/ram0", |_, inner| inner.is_empty()).unwrap();
    assert!(root, "the volume root has an empty inner path");
    assert_eq!(mounts().with("/mnt/nope/x", |_, _| ()).unwrap_err(), "no such mount (try `mount`)");
    assert_eq!(mounts().with("/dev/ram0", |_, _| ()).unwrap_err(), "not under /mnt");
}

#[test]
fn files_written_through_one_path_read_back_through_it() {
    let _h = harness();
    mounts().mount(&DEV0).expect("mount");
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
    mounts().mount(&DEV0).expect("mount 0");
    assert_eq!(
        mounts().with_two("/mnt/ram0/a", "/mnt/ram1/b", |_, _, _, _| ()).unwrap_err(),
        "destination volume is not mounted (see `mount`)"
    );
    mounts().mount(&DEV1).expect("mount 1");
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
    mounts().mount(&DEV0).expect("mount 0");
    mounts().mount(&DEV1).expect("mount 1");
    assert!(mounts().unmount("ram0"));
    assert!(!mounts().unmount("ram0"), "already gone");
    assert_eq!(names(), ["ram1"]);
    mounts().unmount_all();
    assert!(names().is_empty());
}

#[test]
fn split_is_the_one_definition_of_an_mnt_path() {
    assert_eq!(Mounts::split("/mnt/emmc0/docs/a.txt"), Some(("emmc0", "docs/a.txt")));
    assert_eq!(Mounts::split("/mnt/emmc0"), Some(("emmc0", "")));
    assert_eq!(Mounts::split("/dev/emmc0"), None);
}
