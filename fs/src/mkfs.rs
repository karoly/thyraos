//! A minimal FAT16 formatter that lays down a demo volume: MBR, boot
//! sector, FATs, and a handful of files the reader can prove itself
//! against, including one long-name file and one multi-cluster file
//! with a verifiable byte pattern. Written for the factory-blank eMMC;
//! everything the reader will ever look at is written explicitly, so
//! stale sectors elsewhere on the device cannot leak in.

use thyra_hal::BlockDevice;

use crate::FsError;

/// Partition geometry: LBA 2048 (the alignment every tool expects),
/// 64 MiB, 4 KiB clusters. Cluster count lands squarely in FAT16.
const PART_LBA: u32 = 2048;
const PART_SECTORS: u32 = 131_072;
const SEC_PER_CLUSTER: u32 = 8;
const RESERVED: u32 = 1;
const NUM_FATS: u32 = 2;
const ROOT_ENTRIES: u32 = 512;
const ROOT_SECTORS: u32 = ROOT_ENTRIES * 32 / 512;
const FAT_SECTORS: u32 = 64; // 16384 FAT16 entries, enough for 16363 clusters
const CLUSTER_BYTES: u32 = SEC_PER_CLUSTER * 512;

pub const README_TEXT: &[u8] = b"Hello from ThyraOS!\n\
This FAT16 volume was written by thyra-fs' mkfs on the kernel's own\n\
block-device driver, and is being read back by its own FAT reader.\n";
pub const NOTES_TEXT: &[u8] = b"Nested directories work too.\n";
pub const LFN_TEXT: &[u8] = b"This file exists to prove long file names survive the trip.\n";
/// The multi-cluster file: 3 clusters of a position-derived pattern.
pub const PATTERN_LEN: u32 = 10_000;

pub fn pattern_byte(i: u32) -> u8 {
    (i.wrapping_mul(31) ^ (i >> 8)) as u8
}

/// 2026-08-04 in FAT's packed date format, so tools that show dates
/// display something sane instead of 1980-00-00.
const DATE: u16 = ((2026 - 1980) << 9) | (8 << 5) | 4;

struct Writer<'d, D: BlockDevice> {
    dev: &'d mut D,
    buf: [u8; 512],
}

impl<D: BlockDevice> Writer<'_, D> {
    fn flush(&mut self, lba: u32) -> Result<(), FsError> {
        self.dev.write_block(lba, &self.buf)?;
        self.buf = [0; 512];
        Ok(())
    }
}

/// Write the demo volume. Destroys whatever the device held.
pub fn mkfs_demo<D: BlockDevice>(dev: &mut D) -> Result<(), FsError> {
    mkfs_demo_with(dev, &[])
}

/// [`mkfs_demo`] plus extra files baked into the root directory
/// (8.3 name, content): how e.g. a loadable app reaches the volume
/// before filesystem write support exists.
pub fn mkfs_demo_with<D: BlockDevice>(
    dev: &mut D,
    extras: &[(&[u8; 11], &[u8])],
) -> Result<(), FsError> {
    // Extras follow the pattern file's chain, from cluster 9. All
    // their FAT entries must fit the one FAT sector this writer
    // maintains (256 entries).
    let mut next_cluster = 9u32;
    for (_, data) in extras {
        next_cluster += (data.len() as u32).div_ceil(CLUSTER_BYTES).max(1);
    }
    if next_cluster > 250 || extras.len() > 8 {
        return Err(FsError::Unsupported("mkfs extras exceed the demo layout"));
    }
    let mut w = Writer { dev, buf: [0; 512] };

    // MBR: one FAT16 partition.
    w.buf[446] = 0x00; // not bootable
    w.buf[446 + 4] = 0x06; // FAT16
    w.buf[446 + 8..446 + 12].copy_from_slice(&PART_LBA.to_le_bytes());
    w.buf[446 + 12..446 + 16].copy_from_slice(&PART_SECTORS.to_le_bytes());
    w.buf[510] = 0x55;
    w.buf[511] = 0xAA;
    w.flush(0)?;

    // Boot sector.
    w.buf[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    w.buf[3..11].copy_from_slice(b"THYRAOS ");
    w.buf[11..13].copy_from_slice(&512u16.to_le_bytes());
    w.buf[13] = SEC_PER_CLUSTER as u8;
    w.buf[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
    w.buf[16] = NUM_FATS as u8;
    w.buf[17..19].copy_from_slice(&(ROOT_ENTRIES as u16).to_le_bytes());
    // total16 = 0, use the 32-bit field (131072 > 65535).
    w.buf[21] = 0xF8; // media: fixed disk
    w.buf[22..24].copy_from_slice(&(FAT_SECTORS as u16).to_le_bytes());
    w.buf[32..36].copy_from_slice(&PART_SECTORS.to_le_bytes());
    w.buf[38] = 0x29; // extended boot signature: label + fstype follow
    w.buf[39..43].copy_from_slice(&0x7A17_05C1u32.to_le_bytes()); // volume id
    w.buf[43..54].copy_from_slice(b"THYRAOS    ");
    w.buf[54..62].copy_from_slice(b"FAT16   ");
    w.buf[510] = 0x55;
    w.buf[511] = 0xAA;
    w.flush(PART_LBA)?;

    // Cluster map. 2: README.TXT, 3: DOCS/, 4: NOTES.TXT, 5: LFN file,
    // 6-8: the pattern file's chain.
    let fat_start = PART_LBA + RESERVED;
    let fat16 = |w: &mut Writer<D>, cl: usize, v: u16| {
        w.buf[cl * 2..cl * 2 + 2].copy_from_slice(&v.to_le_bytes());
    };
    for copy in 0..NUM_FATS {
        fat16(&mut w, 0, 0xFFF8);
        fat16(&mut w, 1, 0xFFFF);
        for cl in 2..=5 {
            fat16(&mut w, cl, 0xFFFF);
        }
        fat16(&mut w, 6, 7);
        fat16(&mut w, 7, 8);
        fat16(&mut w, 8, 0xFFFF);
        // Extra files: contiguous chains from cluster 9.
        let mut cl = 9u32;
        for (_, data) in extras {
            let n = (data.len() as u32).div_ceil(CLUSTER_BYTES).max(1);
            for i in 0..n {
                let v = if i == n - 1 { 0xFFFF } else { (cl + i + 1) as u16 };
                fat16(&mut w, (cl + i) as usize, v);
            }
            cl += n;
        }
        w.flush(fat_start + copy * FAT_SECTORS)?;
        // The rest of each FAT must read as free: write it clean rather
        // than trusting the device to be blank.
        for s in 1..FAT_SECTORS {
            w.flush(fat_start + copy * FAT_SECTORS + s)?;
        }
    }

    // Root directory.
    let root_start = fat_start + NUM_FATS * FAT_SECTORS;
    dir_entry(&mut w.buf, 0, b"THYRAOS    ", 0x08, 0, 0); // volume label
    dir_entry(&mut w.buf, 1, b"README  TXT", 0x20, 2, README_TEXT.len() as u32);
    dir_entry(&mut w.buf, 2, b"DOCS       ", 0x10, 3, 0);
    // "long-filename-test.txt" splits into 13-char LFN pieces, stored
    // last piece first, ahead of the 8.3 alias.
    lfn_entry(&mut w.buf, 3, 2, true, b"-test.txt", b"LONGFI~1TXT");
    lfn_entry(&mut w.buf, 4, 1, false, b"long-filename", b"LONGFI~1TXT");
    dir_entry(&mut w.buf, 5, b"LONGFI~1TXT", 0x20, 5, LFN_TEXT.len() as u32);
    dir_entry(&mut w.buf, 6, b"PATTERN BIN", 0x20, 6, PATTERN_LEN);
    let mut cl = 9u32;
    for (slot, (name, data)) in extras.iter().enumerate() {
        dir_entry(&mut w.buf, 7 + slot, name, 0x20, cl as u16, data.len() as u32);
        cl += (data.len() as u32).div_ceil(CLUSTER_BYTES).max(1);
    }
    w.flush(root_start)?;
    for s in 1..ROOT_SECTORS {
        w.flush(root_start + s)?;
    }

    // Data area.
    let data_start = root_start + ROOT_SECTORS;
    let cluster_lba = |cl: u32| data_start + (cl - 2) * SEC_PER_CLUSTER;

    write_file(&mut w, cluster_lba(2), README_TEXT)?;

    // DOCS/: dot entries plus NOTES.TXT; the whole cluster is written
    // so no stale entries can appear in a listing.
    dir_entry(&mut w.buf, 0, b".          ", 0x10, 3, 0);
    dir_entry(&mut w.buf, 1, b"..         ", 0x10, 0, 0);
    dir_entry(&mut w.buf, 2, b"NOTES   TXT", 0x20, 4, NOTES_TEXT.len() as u32);
    w.flush(cluster_lba(3))?;
    for s in 1..SEC_PER_CLUSTER {
        w.flush(cluster_lba(3) + s)?;
    }

    write_file(&mut w, cluster_lba(4), NOTES_TEXT)?;
    write_file(&mut w, cluster_lba(5), LFN_TEXT)?;

    // The pattern file spans clusters 6-8 contiguously.
    let mut i = 0u32;
    let mut lba = cluster_lba(6);
    while i < PATTERN_LEN {
        for b in w.buf.iter_mut() {
            if i < PATTERN_LEN {
                *b = pattern_byte(i);
                i += 1;
            }
        }
        w.flush(lba)?;
        lba += 1;
    }

    // Extra files, on their contiguous chains.
    let mut cl = 9u32;
    for (_, data) in extras {
        write_file(&mut w, cluster_lba(cl), data)?;
        cl += (data.len() as u32).div_ceil(CLUSTER_BYTES).max(1);
    }
    Ok(())
}

fn write_file<D: BlockDevice>(w: &mut Writer<D>, lba: u32, data: &[u8]) -> Result<(), FsError> {
    for (s, chunk) in data.chunks(512).enumerate() {
        w.buf[..chunk.len()].copy_from_slice(chunk);
        w.flush(lba + s as u32)?;
    }
    Ok(())
}

fn dir_entry(sector: &mut [u8; 512], slot: usize, name83: &[u8; 11], attr: u8, cluster: u16, size: u32) {
    let e = &mut sector[slot * 32..slot * 32 + 32];
    e[..11].copy_from_slice(name83);
    e[11] = attr;
    e[16..18].copy_from_slice(&DATE.to_le_bytes()); // creation date
    e[18..20].copy_from_slice(&DATE.to_le_bytes()); // access date
    e[24..26].copy_from_slice(&DATE.to_le_bytes()); // write date
    e[26..28].copy_from_slice(&cluster.to_le_bytes());
    e[28..32].copy_from_slice(&size.to_le_bytes());
}

/// One long-name piece: 13 UTF-16 units from `text` (NUL-padded ASCII),
/// tagged with its sequence number and the alias' checksum.
fn lfn_entry(
    sector: &mut [u8; 512],
    slot: usize,
    seq: u8,
    last: bool,
    text: &[u8],
    alias: &[u8; 11],
) {
    let e = &mut sector[slot * 32..slot * 32 + 32];
    e[0] = seq | if last { 0x40 } else { 0 };
    e[11] = 0x0F;
    e[13] = crate::checksum(alias);
    const OFFS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
    let mut ended = false;
    for (i, off) in OFFS.iter().enumerate() {
        let unit: u16 = match text.get(i) {
            Some(0) | None if ended => 0xFFFF, // padding after the terminator
            Some(0) | None => {
                ended = true;
                0x0000
            }
            Some(&c) => c as u16,
        };
        e[*off..*off + 2].copy_from_slice(&unit.to_le_bytes());
    }
}
