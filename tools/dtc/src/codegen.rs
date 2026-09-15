//! From a parsed board tree to the Rust consts a board crate exports.
//!
//! The binding vocabulary (every fact a board declares today):
//!
//! - `cpus { cluster-x { label = "M7"; core-y { label = "M7_0";
//!   arch = "armv7e-m"; clock-mhz = <400>; }; }; }` → a
//!   `thyra_hal::cpus!` invocation (same macro, same symbolic ids).
//! - `serial@... { reg = <base size>; interrupts = <n>;
//!   clock-frequency = <hz>; reg-shift = <s>; pins = "PB10.7", ...;
//!   thyra,export = "CONSOLE"; thyra,pin-exports = "CONSOLE_TX", ...; }`
//!   → a `UartNode` plus one `PinRef` per exported pin.
//! - Any node with `reg`, `thyra,export` and compatible `thyra,mmio` →
//!   an `MmioNode` (`interrupts`/`clock-frequency` optional); with
//!   compatible `thyra,region` → a `MemRegion`.
//! - `leds { led-x { label = "LD6"; gpios = "PI13"; active-low?; }; }`
//!   → `LED_NAMES` + `LED_NODES`; `buttons { ... }` likewise.
//! - `memory-map { m { label = "FLASH"; kind = "flash"; reg = <b l>;
//!   speed = "..."; }; }` → `MEMORIES`, in declaration order.
//! - `pins { NAME = "PA8.1"; ... }` → one `PinRef` const per property.
//! - `constants-u32 { NAME = <v>; }`, `constants-usize`,
//!   `constants-u8` → plain consts.
//!
//! Pin syntax: `P<bank><line>[.<af>]`, the same names the schematic
//! uses; the bank letter maps to the vendor-neutral port index.

use crate::{Node, Value};

#[derive(Debug)]
pub struct CodegenError(pub String);

impl std::fmt::Display for CodegenError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "dts codegen: {}", self.0)
    }
}

fn err(msg: impl Into<String>) -> CodegenError {
    CodegenError(msg.into())
}

/// "PB10.7" → PinRef literal text.
fn pin_ref(spec: &str) -> Result<String, CodegenError> {
    let spec = spec.trim();
    // Flat-GPIO dialect: `G62` is controller-wide index 62 (port 0),
    // the RTD16xx style; indices may exceed a port's 16 lines.
    if let Some(idx) = spec.strip_prefix('G') {
        let pin: u8 = idx
            .parse()
            .map_err(|_| err(format!("pin '{spec}': bad flat index")))?;
        return Ok(format!(
            "thyra_hal::dt::PinRef {{ port: 0, pin: {pin}, af: 0 }}"
        ));
    }
    let rest = spec
        .strip_prefix('P')
        .ok_or_else(|| err(format!("pin '{spec}': expected P<bank><line>[.<af>] or G<index>")))?;
    let first = rest
        .chars()
        .next()
        .ok_or_else(|| err(format!("pin '{spec}': empty")))?;
    // Two vendor dialects, told apart by the bank: a letter is the
    // STM32 style (`PB10.7` = bank B line 10, AF7); a digit is the
    // numeric-port style (`P3.6` or `P1.5.2` = port.pin[.alt]), used
    // by the XMC and i.MX families.
    let (port, line, af) = if first.is_ascii_uppercase() {
        let rest_after = &rest[1..];
        let (l, a) = match rest_after.split_once('.') {
            Some((l, a)) => {
                (l, a.parse::<u8>().map_err(|_| err(format!("pin '{spec}': bad af")))?)
            }
            None => (rest_after, 0),
        };
        (first as u8 - b'A', l, a)
    } else if first.is_ascii_digit() {
        let mut parts = rest.split('.');
        let port: u8 = parts
            .next()
            .and_then(|p| p.parse().ok())
            .ok_or_else(|| err(format!("pin '{spec}': bad port")))?;
        let line = parts
            .next()
            .ok_or_else(|| err(format!("pin '{spec}': numeric style needs P<port>.<pin>")))?;
        let af = match parts.next() {
            Some(a) => a.parse::<u8>().map_err(|_| err(format!("pin '{spec}': bad alt")))?,
            None => 0,
        };
        (port, line, af)
    } else {
        return Err(err(format!("pin '{spec}': bad bank")));
    };
    let pin: u8 = line.parse().map_err(|_| err(format!("pin '{spec}': bad line")))?;
    // Line-count ceiling to catch typos, per dialect: the lettered
    // STM32 banks are 16 lines, the numeric-port families run wider
    // (the nRF's P0 has 32). Beyond these is a mistake, not a pin.
    let max_line = if first.is_ascii_uppercase() { 15 } else { 31 };
    if pin > max_line {
        return Err(err(format!("pin '{spec}': line {pin} > {max_line}")));
    }
    Ok(format!(
        "thyra_hal::dt::PinRef {{ port: {port}, pin: {pin}, af: {af} }}"
    ))
}

fn irq_text(node: &Node) -> String {
    match node.cell("interrupts") {
        Some(n) => format!("Some({n})"),
        None => "None".into(),
    }
}

fn mmio_text(node: &Node) -> Result<String, CodegenError> {
    let reg = node
        .cells("reg")
        .filter(|r| !r.is_empty())
        .ok_or_else(|| err(format!("node '{}': missing reg", node.name)))?;
    let clock = node.cell("clock-frequency").unwrap_or(0);
    Ok(format!(
        "thyra_hal::dt::MmioNode {{ base: {:#x}, irq: {}, clock_hz: {} }}",
        reg[0],
        irq_text(node),
        clock
    ))
}

/// Generate the full consts module for a board tree.
pub fn board_consts(root: &Node) -> Result<String, CodegenError> {
    let mut out = String::from(
        "// GENERATED by thyra-dtc from board.dts; edit the tree, not this.\n\n",
    );

    let mut has_leds = false;
    let mut has_buttons = false;
    for node in &root.children {
        match node.name.as_str() {
            "cpus" => gen_cpus(node, &mut out)?,
            "leds" => {
                has_leds = true;
                gen_led_set(node, &mut out, "LED", "LedNode")?
            }
            "buttons" => {
                has_buttons = true;
                gen_led_set(node, &mut out, "BUTTON", "ButtonNode")?
            }
            "memory-map" => gen_memories(node, &mut out)?,
            "pins" => gen_pins(node, &mut out)?,
            "pin-arrays" => gen_pin_arrays(node, &mut out)?,
            "constants-u32" => gen_consts(node, &mut out, "u32")?,
            "constants-usize" => gen_consts(node, &mut out, "usize")?,
            "constants-u8" => gen_consts(node, &mut out, "u8")?,
            "constants-u64" => gen_consts(node, &mut out, "u64")?,
            _ => gen_device(node, &mut out)?,
        }
    }
    // Ownership is a shared SEMANTIC, so it is generated, not
    // hand-copied per board: naming the driver family in the tree
    // (`thyra,driver-family = "stm32h7"`) emits the board's `Led` and
    // `Button` types (the generic board devices over that family's
    // owned pins) and the take_* layer that binds them. The mechanism
    // (atomic claim, second take gets None) is identical everywhere by
    // construction.
    if let Some(family) = root.str_prop("thyra,driver-family") {
        if has_leds || has_buttons {
            gen_ownership(family, has_leds, has_buttons, &mut out);
        }
    } else if has_buttons {
        out.push_str("\nfn __thyra_button_state(_i: usize) {\n    thyra_kernel::kprintln!(\"  no driver family to read the pad\");\n}\n");
    }
    // The spans the tree sets aside for one named purpose. The kernel
    // reserves them at boot, so a driver that would take one over is
    // refused and told which region it hit.
    let regions: Vec<String> = root
        .children
        .iter()
        .filter(|n| n.str_prop("compatible") == Some("thyra,region"))
        .filter_map(|n| {
            let export = n.str_prop("thyra,export")?;
            let reg = n.cells("reg").filter(|r| r.len() == 2)?;
            Some(format!("(\"{export}\", {:#x}, {:#x})", reg[0], reg[1]))
        })
        .collect();
    out.push_str(&format!(
        "\n/// The spans this tree sets aside for one purpose each, as\n/// `(name, base, len)`: the kernel reserves them at boot.\npub const REGIONS: [(&str, usize, usize); {}] = [{}];\n",
        regions.len(),
        regions.join(", ")
    ));

    // Which device holds the filesystem mounted at `/`, when the board
    // says one does. A node path rather than a device name: the
    // registry entry already carries the node it bound, names are only
    // twelve bytes wide, and a device renamed later should not silently
    // stop being the root.
    //
    // `thyra,export` cannot carry this. It is one string per node, the
    // storage nodes already spend it, and it generates a register base
    // rather than anything the mount table could match on.
    //
    // Emitted on every board, `None` where the tree says nothing, so
    // that the images which read it compile everywhere.
    let roots: Vec<&str> = root
        .children
        .iter()
        .filter(|n| n.flag("thyra,root"))
        .map(|n| n.name.as_str())
        .collect();
    if roots.len() > 1 {
        return Err(err(format!(
            "more than one node carries thyra,root ({}); a board has one root",
            roots.join(", ")
        )));
    }
    out.push_str(&format!(
        "\n/// The node whose device carries the filesystem mounted at `/`,\n/// when this board declares one.\npub const ROOT_NODE: Option<&str> = {};\n",
        match roots.first() {
            Some(n) => format!("Some(\"/{n}\")"),
            None => "None".to_string(),
        }
    ));

    // The node of a read-only volume the image carries, when a board
    // with no storage of its own declares one. Emitted on every board,
    // `None` where the tree says nothing, like the root above.
    let romdisk = root
        .children
        .iter()
        .find(|n| n.str_prop("compatible") == Some("thyra,romdisk"))
        .map(|n| n.name.as_str());
    out.push_str(&format!(
        "\n/// The node of the read-only volume this image carries, when\n/// this board declares one.\npub const ROMDISK_NODE: Option<&str> = {};\n",
        match romdisk {
            Some(n) => format!("Some(\"/{n}\")"),
            None => "None".to_string(),
        }
    ));

    // Everything the board contributes to the registry: its own
    // `devices.rs`, then the tree's LEDs and buttons. The chip image
    // calls this once, after registering the chip's own devices.
    let family = root.str_prop("thyra,driver-family").is_some();
    out.push_str("\n/// Register the board's devices, and reserve the spans its tree set\n/// aside: the regions first, so a driver registering below cannot\n/// take one over.\npub fn register_devices() {\n    for (name, base, len) in REGIONS {\n        let _ = thyra_kernel::mem::reserve(base, len, name);\n    }\n    crate::devices::register();\n");
    if family && has_leds {
        out.push_str("    for d in LED_DEVICES.iter() {\n        let _ = thyra_kernel::dev::register(d);\n    }\n    thyra_kernel::api::set_led_hook(__thyra_led_set);\n");
    }
    if family && has_buttons {
        out.push_str("    for d in BUTTON_DEVICES.iter() {\n        let _ = thyra_kernel::dev::register(d);\n    }\n");
    }
    out.push_str("}\n");
    Ok(out)
}

fn gen_ownership(family: &str, leds: bool, buttons: bool, out: &mut String) {
    let gpio = format!("thyra_drivers::{family}::gpio");
    if leds {
        out.push_str(&format!(
            "\n/// This board's LED: the generic board device over the family's output pin.\npub type Led = thyra_board_devices::Led<{gpio}::Output>;\n"
        ));
    }
    if buttons {
        out.push_str(&format!(
            "\n/// This board's button: the generic board device over the family's input pin.\npub type Button = thyra_board_devices::Button<{gpio}::Input>;\n"
        ));
    }
    // Ownership is the registry's: `claim` records the calling thread
    // against the device and refuses a second taker; the handle gives
    // the device back when it drops, and the scheduler gives back
    // whatever a thread held when it exits.
    if leds {
        out.push_str(
            "\n/// Claim the LED at silkscreen index `i` ([`LED_NAMES`]); `None` if it\n/// does not exist or is already owned.\npub fn take_led(i: usize) -> Option<Led> {\n    (i < LED_NAMES.len() && thyra_kernel::dev::claim(&LED_DEVICES[i]))\n        .then(|| Led::bind_registered(LED_NODES[i], &LED_DEVICES[i], &__THYRA_LED_STATE[i]))\n}\n",
        );
        // The application ABI's LED backend. Generated here, and
        // installed by `register_devices`, because a board's LEDs are
        // registered on every image that has the board: an app asking
        // for one should not depend on which example the image was
        // built with. It binds the pin for the poke instead of
        // claiming the device, which is what `take_led` is for: a
        // program blinking an LED should not take it from whoever
        // holds it, and the `state` file is kept in step either way.
        out.push_str(
            "\n/// `api.led_set(i, on)`: drive a board LED from an application.\nfn __thyra_led_set(i: u32, on: bool) -> bool {\n    let i = i as usize;\n    if i >= LED_NAMES.len() {\n        return false;\n    }\n    let mut led = Led::bind(LED_NODES[i]);\n    if on {\n        led.on();\n    } else {\n        led.off();\n    }\n    __THYRA_LED_STATE[i].store(\n        if on { thyra_board_devices::LED_STATE_ON } else { thyra_board_devices::LED_STATE_OFF },\n        core::sync::atomic::Ordering::Relaxed,\n    );\n    true\n}\n",
        );
    }
    if buttons {
        out.push_str(
            "\n/// Claim the button at silkscreen index `i` ([`BUTTON_NAMES`]).\npub fn take_button(i: usize) -> Option<Button> {\n    (i < BUTTON_NAMES.len() && thyra_kernel::dev::claim(&BUTTON_DEVICES[i]))\n        .then(|| Button::bind_registered(BUTTON_NODES[i], &BUTTON_DEVICES[i]))\n}\n\n/// A button's `state` file: the pad now, read through a handle of its own.\nfn __thyra_button_state(i: usize) {\n    let b = Button::bind(BUTTON_NODES[i]);\n    thyra_kernel::kprintln!(\"  {}\", if b.is_pressed() { \"pressed\" } else { \"released\" });\n}\n",
        );
    }
}

fn export_name<'n>(node: &'n Node) -> Option<&'n str> {
    node.str_prop("thyra,export")
}

fn gen_device(node: &Node, out: &mut String) -> Result<(), CodegenError> {
    let Some(export) = export_name(node) else {
        return Ok(()); // documentation-only node (model, chosen, ...)
    };
    let compatible = node.str_prop("compatible").unwrap_or("");
    if compatible == "thyra,region" {
        let reg = node
            .cells("reg")
            .filter(|r| r.len() == 2)
            .ok_or_else(|| err(format!("region '{}': reg = <base len> required", node.name)))?;
        out.push_str(&format!(
            "pub const {export}: thyra_hal::dt::MemRegion = thyra_hal::dt::MemRegion {{ base: {:#x}, len: {:#x} }};\n",
            reg[0], reg[1]
        ));
    } else if node.prop("reg-shift").is_some() {
        out.push_str(&format!(
            "pub const {export}: thyra_hal::dt::UartNode = thyra_hal::dt::UartNode {{ mmio: {}, reg_shift: {} }};\n",
            mmio_text(node)?,
            node.cell("reg-shift").unwrap_or(0)
        ));
    } else if node.prop("reg").is_none() {
        // A block with no registers anyone has published: the tree can
        // say it exists, what it is called and which interrupt it
        // raises, and nothing more, so only the path const follows.
        // The MCXN947's NPU was the first such block, until its
        // reference manual placed it.
    } else {
        out.push_str(&format!(
            "pub const {export}: thyra_hal::dt::MmioNode = {};\n",
            mmio_text(node)?
        ));
    }
    // Deployment policy the board declares about the device (the
    // standard devicetree `read-only` idea, prefixed like our other
    // properties): every exported device gets the const, so flipping
    // the policy is a board.dts edit and nothing else.
    out.push_str(&format!(
        "pub const {export}_READ_ONLY: bool = {};\n",
        node.flag("thyra,read-only")
    ));
    // The node's path under `/dt`, for the driver's registry entry to
    // name the node it bound.
    out.push_str(&format!("pub const {export}_PATH: &str = \"/{}\";\n", node.name));
    // Exported pins ride along, paired positionally with `pins`.
    let exports = node.strings("thyra,pin-exports").unwrap_or(&[]);
    let pins = node.strings("pins").unwrap_or(&[]);
    if exports.len() > pins.len() {
        return Err(err(format!("node '{}': more pin-exports than pins", node.name)));
    }
    for (name, spec) in exports.iter().zip(pins) {
        out.push_str(&format!(
            "pub const {name}: thyra_hal::dt::PinRef = {};\n",
            pin_ref(spec)?
        ));
    }
    Ok(())
}

fn gen_cpus(node: &Node, out: &mut String) -> Result<(), CodegenError> {
    out.push_str("thyra_hal::cpus! {\n");
    for cluster in &node.children {
        // A child named `solo` holds cores outside the cluster topology
        // (a companion MCU like the i.MX7's M4): same macro form.
        if cluster.name == "solo" {
            out.push_str("    solo { ");
            let mut first = true;
            for core in &cluster.children {
                let name = core
                    .str_prop("label")
                    .ok_or_else(|| err(format!("core '{}': label required", core.name)))?;
                let arch = core
                    .str_prop("arch")
                    .ok_or_else(|| err(format!("core '{name}': arch required")))?;
                let mhz = core.cell("clock-mhz").unwrap_or(0);
                if !first {
                    out.push_str(", ");
                }
                first = false;
                out.push_str(&format!("{name} {{ arch: \"{arch}\", mhz: {mhz} }}"));
            }
            out.push_str(" }\n");
            continue;
        }
        let label = cluster
            .str_prop("label")
            .ok_or_else(|| err(format!("cluster '{}': label required", cluster.name)))?;
        out.push_str(&format!("    cluster {label} {{ "));
        let mut first = true;
        for core in &cluster.children {
            let name = core
                .str_prop("label")
                .ok_or_else(|| err(format!("core '{}': label required", core.name)))?;
            let arch = core
                .str_prop("arch")
                .ok_or_else(|| err(format!("core '{name}': arch required")))?;
            let mhz = core.cell("clock-mhz").unwrap_or(0);
            if !first {
                out.push_str(", ");
            }
            first = false;
            out.push_str(&format!("{name} {{ arch: \"{arch}\", mhz: {mhz} }}"));
        }
        out.push_str(" }\n");
    }
    out.push_str("}\n");
    Ok(())
}

fn gen_led_set(
    node: &Node,
    out: &mut String,
    prefix: &str,
    ty: &str,
) -> Result<(), CodegenError> {
    let mut names = Vec::new();
    let mut nodes = Vec::new();
    for child in &node.children {
        let label = child
            .str_prop("label")
            .ok_or_else(|| err(format!("{}: '{}' needs a label", node.name, child.name)))?;
        let gpio = child
            .str_prop("gpios")
            .ok_or_else(|| err(format!("{}: '{label}' needs gpios", node.name)))?;
        names.push(format!("\"{label}\""));
        nodes.push(format!(
            "thyra_board_devices::{ty} {{ pin: {}, active_high: {} }}",
            pin_ref(gpio)?,
            !child.flag("active-low")
        ));
    }
    out.push_str(&format!(
        "pub const {prefix}_NAMES: [&str; {}] = [{}];\n",
        names.len(),
        names.join(", ")
    ));
    out.push_str(&format!(
        "pub const {prefix}_NODES: [thyra_board_devices::{ty}; {}] = [\n    {},\n];\n",
        nodes.len(),
        nodes.join(",\n    ")
    ));
    // The registry entries: one device per node, named by index
    // (`led0`, `button1`), bound to its tree node, with a `state`
    // file (an LED's last driven level, a button's level now).
    let kind = prefix.to_lowercase();
    let mut devices = Vec::new();
    let mut status_fns = String::new();
    for (i, child) in node.children.iter().enumerate() {
        let label = child.str_prop("label").unwrap_or("?");
        let gpio = child.str_prop("gpios").unwrap_or("?");
        let polarity = if child.flag("active-low") { "low" } else { "high" };
        let status_fn = format!("__thyra_{kind}_status_{i}");
        if prefix == "LED" {
            status_fns.push_str(&format!(
                "fn {status_fn}() {{\n    thyra_kernel::kprintln!(\"  {{}}\", match __THYRA_LED_STATE[{i}].load(core::sync::atomic::Ordering::Relaxed) {{\n        thyra_board_devices::LED_STATE_ON => \"on\",\n        thyra_board_devices::LED_STATE_OFF => \"off\",\n        _ => \"never driven\",\n    }});\n}}\n"
            ));
        } else {
            status_fns.push_str(&format!(
                "fn {status_fn}() {{\n    __thyra_button_state({i});\n}}\n"
            ));
        }
        devices.push(format!(
            "thyra_kernel::dev::Device {{ name: \"{kind}{i}\", class: thyra_kernel::dev::Class::Other(\"{kind}\"), info: \"{label} on {gpio}, active {polarity}\", node: Some(\"/{}/{}\"), block: None, flash: None, reserved: 0, status: Some({status_fn}) }}",
            node.name, child.name
        ));
    }
    if prefix == "LED" {
        out.push_str(&format!(
            "static __THYRA_LED_STATE: [core::sync::atomic::AtomicU8; {}] = [const {{ core::sync::atomic::AtomicU8::new(0) }}; {}];\n",
            nodes.len(),
            nodes.len()
        ));
    }
    out.push_str(&status_fns);
    out.push_str(&format!(
        "/// The registry entries for the tree's {kind}s, `{kind}0` up, each bound to its node.\npub static {prefix}_DEVICES: [thyra_kernel::dev::Device; {}] = [\n    {},\n];\n",
        devices.len(),
        devices.join(",\n    ")
    ));
    Ok(())
}

fn gen_memories(node: &Node, out: &mut String) -> Result<(), CodegenError> {
    let mut entries = Vec::new();
    for child in &node.children {
        let label = child
            .str_prop("label")
            .ok_or_else(|| err(format!("memory-map: '{}' needs a label", child.name)))?;
        let kind = match child.str_prop("kind") {
            Some("dram") => "Dram",
            Some("sram") => "Sram",
            Some("tcm") => "Tcm",
            Some("flash") => "Flash",
            Some("backup") => "Backup",
            other => return Err(err(format!("memory-map '{label}': bad kind {other:?}"))),
        };
        let reg = child
            .cells("reg")
            .filter(|r| r.len() == 2)
            .ok_or_else(|| err(format!("memory-map '{label}': reg = <base len> required")))?;
        let speed = child.str_prop("speed").unwrap_or("");
        entries.push(format!(
            "thyra_hal::dt::MemNode {{ name: \"{label}\", kind: thyra_hal::dt::MemKind::{kind}, base: {:#x}, len: {:#x}, speed: \"{speed}\" }}",
            reg[0], reg[1]
        ));
    }
    out.push_str(&format!(
        "pub const MEMORIES: [thyra_hal::dt::MemNode; {}] = [\n    {},\n];\n",
        entries.len(),
        entries.join(",\n    ")
    ));
    Ok(())
}

fn gen_pins(node: &Node, out: &mut String) -> Result<(), CodegenError> {
    for (name, value) in &node.props {
        let Value::Strings(specs) = value else {
            return Err(err(format!("pins: '{name}' must be a pin string")));
        };
        let spec = specs.first().ok_or_else(|| err(format!("pins: '{name}' empty")))?;
        out.push_str(&format!(
            "pub const {name}: thyra_hal::dt::PinRef = {};\n",
            pin_ref(spec)?
        ));
    }
    Ok(())
}

/// `pin-arrays { SD_PINS = "P3.6", "P3.5", ...; }` → a `[PinRef; N]`
/// const, for pin groups a controller consumes as a unit.
fn gen_pin_arrays(node: &Node, out: &mut String) -> Result<(), CodegenError> {
    for (name, value) in &node.props {
        let Value::Strings(specs) = value else {
            return Err(err(format!("pin-arrays: '{name}' must be pin strings")));
        };
        let refs: Result<Vec<_>, _> = specs.iter().map(|s| pin_ref(s)).collect();
        let refs = refs?;
        out.push_str(&format!(
            "pub const {name}: [thyra_hal::dt::PinRef; {}] = [\n    {},\n];\n",
            refs.len(),
            refs.join(",\n    ")
        ));
    }
    Ok(())
}

fn gen_consts(node: &Node, out: &mut String, ty: &str) -> Result<(), CodegenError> {
    for (name, value) in &node.props {
        let Value::Cells(cells) = value else {
            return Err(err(format!("{}: '{name}' must be cells", node.name)));
        };
        let v = cells.first().ok_or_else(|| err(format!("'{name}': empty cells")))?;
        out.push_str(&format!("pub const {name}: {ty} = {v:#x};\n"));
    }
    Ok(())
}
