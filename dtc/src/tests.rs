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
        cluster-0 { label = "CM7"; core-0 { label = "CM7_0"; arch = "armv7e-m"; clock-mhz = <400>; }; };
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
        "thyra_hal::dt::LedNode { pin: thyra_hal::dt::PinRef { port: 8, pin: 13, af: 0 }, active_high: true }",
        "thyra_hal::dt::LedNode { pin: thyra_hal::dt::PinRef { port: 9, pin: 2, af: 0 }, active_high: false }",
        "name: \"FLASH\", kind: thyra_hal::dt::MemKind::Flash, base: 0x8000000, len: 0x200000",
        "cluster CM7 { CM7_0 { arch: \"armv7e-m\", mhz: 400 } }",
        "pub const D5: thyra_hal::dt::PinRef = thyra_hal::dt::PinRef { port: 0, pin: 8, af: 1 };",
        "pub const APB1_HZ: u32 = 0x5f5e100;",
        "pub const SHARED: thyra_hal::dt::MemRegion = thyra_hal::dt::MemRegion { base: 0x30040000, len: 0x8000 };",
    ] {
        assert!(code.contains(expected), "missing:\n{expected}\nin:\n{code}");
    }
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
