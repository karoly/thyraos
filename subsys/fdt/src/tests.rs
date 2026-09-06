//! Host tests against real QEMU-generated DTBs (the exact machine
//! configs xtask boots), plus malformed-input cases. The fixtures were
//! dumped with `-machine virt,dumpdtb=...` and truncated to their
//! self-declared content size.

use super::*;

const AARCH64: &[u8] = include_bytes!("../fixtures/qemu-virt-aarch64.dtb");
const RISCV64: &[u8] = include_bytes!("../fixtures/qemu-virt-riscv64.dtb");

#[test]
fn parses_headers() {
    for blob in [AARCH64, RISCV64] {
        let fdt = Fdt::new(blob).unwrap();
        assert_eq!(fdt.total_size(), blob.len());
        assert_eq!(fdt.root().unwrap().name(), "");
    }
}

#[test]
fn root_properties_read() {
    let fdt = Fdt::new(AARCH64).unwrap();
    let root = fdt.root().unwrap();
    assert_eq!(root.prop_str("compatible").unwrap(), Some("linux,dummy-virt"));
    assert_eq!(root.prop_u32("#address-cells").unwrap(), Some(2));
    assert_eq!(root.prop_u32("#size-cells").unwrap(), Some(2));
}

#[test]
fn memory_node_decodes_512m() {
    let fdt = Fdt::new(AARCH64).unwrap();
    let mem = fdt.find("/memory@40000000").unwrap().expect("memory node");
    assert_eq!(mem.prop_str("device_type").unwrap(), Some("memory"));
    let mut regions = Vec::new();
    mem.reg(2, 2, |addr, size| {
        regions.push((addr, size));
        true
    })
    .unwrap();
    assert_eq!(regions, [(0x4000_0000, 512 * 1024 * 1024)]);
}

#[test]
fn find_without_unit_address_matches() {
    let fdt = Fdt::new(AARCH64).unwrap();
    assert!(fdt.find("/memory").unwrap().is_some());
    assert!(fdt.find("/nonexistent").unwrap().is_none());
}

#[test]
fn compatible_search_finds_the_uart() {
    let fdt = Fdt::new(AARCH64).unwrap();
    let mut uarts = Vec::new();
    fdt.find_compatible("arm,pl011", |node| {
        let mut base = 0;
        node.reg(2, 2, |a, _| {
            base = a;
            false
        })
        .unwrap();
        uarts.push((node.name().to_string(), base));
        true
    })
    .unwrap();
    // QEMU virt puts the PL011 at 0x0900_0000: the same address our
    // compile-time board crate declares. Two sources, one fact.
    assert_eq!(uarts, [("pl011@9000000".to_string(), 0x0900_0000)]);
}

#[test]
fn riscv_soc_walk_and_chosen() {
    let fdt = Fdt::new(RISCV64).unwrap();
    let mut ns16550 = Vec::new();
    fdt.find_compatible("ns16550a", |node| {
        ns16550.push(node.name().to_string());
        true
    })
    .unwrap();
    assert_eq!(ns16550, ["serial@10000000"]);

    let chosen = fdt.find("/chosen").unwrap().expect("chosen");
    let stdout = chosen.prop_str("stdout-path").unwrap().expect("stdout-path");
    assert!(stdout.contains("serial@10000000"), "{stdout}");

    let cpus = fdt.find("/cpus").unwrap().expect("cpus");
    assert_eq!(cpus.prop_u32("timebase-frequency").unwrap(), Some(10_000_000));
}

#[test]
fn walk_visits_every_node_once() {
    let fdt = Fdt::new(RISCV64).unwrap();
    let mut count = 0;
    let mut max_depth = 0;
    fdt.walk(|depth, _| {
        count += 1;
        max_depth = max_depth.max(depth);
        true
    })
    .unwrap();
    assert!(count > 10, "{count}");
    assert!(max_depth >= 2, "{max_depth}");

    // Early stop works.
    let mut seen = 0;
    fdt.walk(|_, _| {
        seen += 1;
        seen < 3
    })
    .unwrap();
    assert_eq!(seen, 3);
}

#[test]
fn children_iterate_immediate_level_only() {
    let fdt = Fdt::new(RISCV64).unwrap();
    let root = fdt.root().unwrap();
    let mut names = Vec::new();
    let mut it = root.children();
    while let Some(c) = it.next().unwrap() {
        names.push(c.name().to_string());
    }
    assert!(names.iter().any(|n| n.starts_with("memory@")), "{names:?}");
    assert!(names.iter().any(|n| n == "cpus"), "{names:?}");
    assert!(names.iter().any(|n| n == "soc"), "{names:?}");
    // Nothing nested (e.g. /soc/serial@...) may appear at this level.
    assert!(!names.iter().any(|n| n.starts_with("serial@")), "{names:?}");
}

#[test]
fn rejects_garbage() {
    assert!(matches!(Fdt::new(&[0u8; 64]), Err(FdtError::BadMagic)));
    assert!(matches!(Fdt::new(&[0xd0, 0x0d]), Err(FdtError::Truncated)));
    // Valid magic, absurd totalsize.
    let mut junk = [0u8; 64];
    junk[..4].copy_from_slice(&MAGIC.to_be_bytes());
    junk[4..8].copy_from_slice(&1_000_000u32.to_be_bytes());
    assert!(matches!(Fdt::new(&junk), Err(FdtError::Truncated)));
    // Truncated mid-structure: declared sizes exceeding the blob.
    let mut trunc = AARCH64.to_vec();
    trunc.truncate(200);
    trunc[4..8].copy_from_slice(&200u32.to_be_bytes());
    assert!(Fdt::new(&trunc).is_err());
}
