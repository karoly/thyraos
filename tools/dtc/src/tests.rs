use crate::{codegen, parse, Value};

const MINI: &str = r#"
/dts-v1/;
/ {
    model = "test-board"; // a line comment
    /* nodes and props of every value shape */
    serial@1000 {
        compatible = "st,stm32-usart";
        reg = <0x1000 0x400>;
        interrupts = <39>;
        clock-frequency = <100000000>;
        reg-shift = <0>;
        pins = "PB10.7", "PB11.7";
        thyra,export = "CONSOLE";
        thyra,pin-exports = "CONSOLE_TX", "CONSOLE_RX";
    };
    leds {
        led-0 { label = "LD6"; gpios = "PI13"; };
        led-1 { label = "LDX"; gpios = "PJ2"; active-low; };
    };
    memory-map {
        m0 { label = "FLASH"; kind = "flash"; reg = <0x08000000 0x200000>; };
    };
    cpus {
        cluster-0 { label = "M7"; core-0 { label = "M7_0"; arch = "armv7e-m"; clock-mhz = <400>; }; };
    };
    pins { D5 = "PA8.1"; BARE = "PA4"; };
    constants-u32 { APB1_HZ = <100000000>; };
    shared {
        compatible = "thyra,region";
        reg = <0x30040000 0x8000>;
        thyra,export = "SHARED";
    };
};
"#;

#[test]
fn parses_shapes() {
    let root = parse(MINI).unwrap();
    assert_eq!(root.str_prop("model"), Some("test-board"));
    let serial = root.child("serial@1000").unwrap();
    assert_eq!(serial.cells("reg"), Some(&[0x1000, 0x400][..]));
    assert_eq!(serial.cell("interrupts"), Some(39));
    assert_eq!(
        serial.strings("pins").map(|s| s.len()),
        Some(2)
    );
    let led1 = root.child("leds").unwrap().child("led-1").unwrap();
    assert!(led1.flag("active-low"));
    assert!(!led1.flag("nonexistent"));
}

#[test]
fn rejects_malformed() {
    assert!(parse("/ { unterminated").is_err());
    assert!(parse("/ { x = ; };").is_err());
    assert!(parse("/ { x = <0xZZ>; };").is_err());
    assert!(parse("/ { x = \"a\", <1>; };").is_err()); // mixed value types
    assert!(parse("no root").is_err());
    let e = parse("/ {\n  y = <1>\n};").unwrap_err(); // missing ';'
    assert_eq!(e.line, 3, "{e}");
}

#[test]
fn generates_expected_consts() {
    let root = parse(MINI).unwrap();
    let code = codegen::board_consts(&root).unwrap();
    for expected in [
        "pub const CONSOLE: thyra_hal::dt::UartNode = thyra_hal::dt::UartNode { mmio: thyra_hal::dt::MmioNode { base: 0x1000, irq: Some(39), clock_hz: 100000000 }, reg_shift: 0 };",
        "pub const CONSOLE_TX: thyra_hal::dt::PinRef = thyra_hal::dt::PinRef { port: 1, pin: 10, af: 7 };",
        "pub const CONSOLE_RX: thyra_hal::dt::PinRef = thyra_hal::dt::PinRef { port: 1, pin: 11, af: 7 };",
        "pub const LED_NAMES: [&str; 2] = [\"LD6\", \"LDX\"];",
        "thyra_board_devices::LedNode { pin: thyra_hal::dt::PinRef { port: 8, pin: 13, af: 0 }, active_high: true }",
        "thyra_board_devices::LedNode { pin: thyra_hal::dt::PinRef { port: 9, pin: 2, af: 0 }, active_high: false }",
        "name: \"FLASH\", kind: thyra_hal::dt::MemKind::Flash, base: 0x8000000, len: 0x200000",
        "cluster M7 { M7_0 { arch: \"armv7e-m\", mhz: 400 } }",
        "pub const D5: thyra_hal::dt::PinRef = thyra_hal::dt::PinRef { port: 0, pin: 8, af: 1 };",
        "pub const APB1_HZ: u32 = 0x5f5e100;",
        "pub const SHARED: thyra_hal::dt::MemRegion = thyra_hal::dt::MemRegion { base: 0x30040000, len: 0x8000 };",
    ] {
        assert!(code.contains(expected), "missing:\n{expected}\nin:\n{code}");
    }
}

/// A board names its root by node, or names none, and never two.
#[test]
fn a_board_declares_at_most_one_root_node() {
    // Absent is the common case: nine of the eleven boards say nothing,
    // and the const still has to exist for the images that read it.
    let root = parse(MINI).unwrap();
    let code = codegen::board_consts(&root).unwrap();
    assert!(
        code.contains("pub const ROOT_NODE: Option<&str> = None;"),
        "a tree with no root must still emit the const:\n{code}"
    );

    let dts = "/ { flash@400c8000 { thyra,root; }; };";
    let root = parse(dts).unwrap();
    let code = codegen::board_consts(&root).unwrap();
    assert!(
        code.contains("pub const ROOT_NODE: Option<&str> = Some(\"/flash@400c8000\");"),
        "the node path is what the registry matches on:\n{code}"
    );

    // Two is a board that cannot say where it boots from.
    let dts = "/ { flash@1 { thyra,root; }; sd@2 { thyra,root; }; };";
    let root = parse(dts).unwrap();
    let e = codegen::board_consts(&root).expect_err("two roots must be refused");
    let msg = format!("{e:?}");
    assert!(msg.contains("flash@1") && msg.contains("sd@2"), "the refusal names both: {msg}");
}

#[test]
fn pin_syntax_errors() {
    for bad in ["QA1", "P9", "PA99", "PA8.x", "pa8"] {
        let dts = format!("/ {{ pins {{ X = \"{bad}\"; }}; }};");
        let root = parse(&dts).unwrap();
        assert!(
            codegen::board_consts(&root).is_err(),
            "'{bad}' should be rejected"
        );
    }
}

#[test]
fn value_shapes_roundtrip() {
    let root = parse("/ { a = <1 0x10 3>; b = \"x\"; c; };").unwrap();
    assert_eq!(root.cells("a"), Some(&[1, 16, 3][..]));
    assert_eq!(root.prop("c"), Some(&Value::Empty));
}

/// dts -> DTB -> thyra-fdt: two independent implementations must agree
/// on the tree.
#[test]
fn dtb_roundtrip_via_kernel_parser() {
    let root = parse(MINI).unwrap();
    let blob = crate::dtb::to_dtb(&root).unwrap();
    let fdt = thyra_fdt::Fdt::new(&blob).unwrap();
    let froot = fdt.root().unwrap();
    assert_eq!(froot.prop_str("model").unwrap(), Some("test-board"));

    let serial = fdt.find("/serial@1000").unwrap().expect("serial node");
    let mut regs = Vec::new();
    serial.reg(1, 1, |a, s| {
        regs.push((a, s));
        true
    })
    .unwrap();
    assert_eq!(regs, [(0x1000, 0x400)]);
    assert!(serial
        .prop_str_list_contains("compatible", "st,stm32-usart")
        .unwrap());
    assert_eq!(
        serial.prop_str("thyra,export").unwrap(),
        Some("CONSOLE")
    );

    let led1 = fdt.find("/leds/led-1").unwrap().expect("led-1");
    assert_eq!(led1.prop_str("gpios").unwrap(), Some("PJ2"));
    assert_eq!(led1.prop("active-low").unwrap().map(|d| d.len()), Some(0));

    // Every node survives, none invented.
    let mut count = 0;
    fdt.walk(|_, _| {
        count += 1;
        true
    })
    .unwrap();
    // root + serial + leds(3) + memory-map(2) + cpus(3) + pins +
    // constants-u32 + shared = 13.
    assert_eq!(count, 13, "node count");
}

#[test]
fn dtb_rejects_wide_cells() {
    let root = parse("/ { x = <0x100000000>; };").unwrap();
    assert!(crate::dtb::to_dtb(&root).is_err());
}

#[test]
fn include_layers_board_over_chip() {
    let dir = std::env::temp_dir().join(format!("thyra-dtc-include-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("chip.dtsi"),
        r#"/dts-v1/;
/ {
    thyra,driver-family = "mcxn";
    cpus { cluster-0 { label = "CPU0"; core-0 { label = "M33_0"; arch = "armv8-m"; clock-mhz = <150>; }; }; };
    memory-map {
        m-ram  { label = "RAM";  kind = "sram"; reg = <0x20000000 0x68000>; speed = "system"; };
        m-ramh { label = "RAMH"; kind = "sram"; reg = <0x20060000 0x8000>; speed = "system"; };
    };
    constants-u32 { XTAL_HZ = <24000000>; CPU_HZ = <150000000>; };
};
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("board.dts"),
        r#"/dts-v1/;
/include/ "chip.dtsi"
/ {
    model = "a board";
    memory-map {
        m-ram  { reg = <0x20000000 0x38000>; };
        m-ext  { label = "DRAM"; kind = "dram"; reg = <0x80000000 0x20000000>; };
    };
    constants-u32 { XTAL_HZ = <16000000>; CONSOLE_IRQ = <39>; };
};
"#,
    )
    .unwrap();
    let (root, files) = crate::parse_file(&dir.join("board.dts")).unwrap();
    assert_eq!(files, vec![dir.join("board.dts"), dir.join("chip.dtsi")]);
    // The chip's facts survive, the board's additions land, and the
    // board's narrower RAM wins in the chip's slot.
    assert_eq!(root.str_prop("thyra,driver-family"), Some("mcxn"));
    assert_eq!(root.str_prop("model"), Some("a board"));
    let mm = root.child("memory-map").unwrap();
    let labels: Vec<&str> = mm.children.iter().map(|c| c.str_prop("label").unwrap()).collect();
    assert_eq!(labels, ["RAM", "RAMH", "DRAM"]);
    assert_eq!(mm.child("m-ram").unwrap().cells("reg"), Some(&[0x2000_0000, 0x38000][..]));
    assert_eq!(mm.child("m-ram").unwrap().str_prop("speed"), Some("system"));
    let k = root.child("constants-u32").unwrap();
    assert_eq!(k.cell("XTAL_HZ"), Some(16_000_000));
    assert_eq!(k.cell("CPU_HZ"), Some(150_000_000));
    assert_eq!(k.cell("CONSOLE_IRQ"), Some(39));
    assert!(root.child("cpus").is_some());
    // The merged tree still generates and still round-trips as a blob.
    codegen::board_consts(&root).unwrap();
    crate::dtb::to_dtb(&root).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn include_needs_a_file_and_may_not_loop() {
    let e = parse("/include/ \"x.dtsi\"\n/ { };").unwrap_err();
    assert!(e.message.contains("parse_file"), "{e}");
    let dir = std::env::temp_dir().join(format!("thyra-dtc-loop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.dts"), "/include/ \"b.dtsi\";\n/ { };").unwrap();
    std::fs::write(dir.join("b.dtsi"), "/include/ \"a.dts\"\n/ { };").unwrap();
    let e = crate::parse_file(&dir.join("a.dts")).unwrap_err();
    assert!(e.message.contains("includes itself"), "{e}");
    let e = crate::parse_file(&dir.join("missing.dts")).unwrap_err();
    assert!(e.message.contains("missing.dts"), "{e}");
    std::fs::remove_dir_all(&dir).unwrap();
}
