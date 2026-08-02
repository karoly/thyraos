//! Build/run automation:
//! `cargo xtask <build|run> <aarch64|riscv64|disco|all> [--release] [--example NAME]`
//!
//! By default the image carries YOUR application (`apps/app`); `--example
//! NAME` swaps in a demo from `examples/` instead (a feature switch on
//! the platform build — no other machinery).
//!
//! QEMU platforms boot in the emulator; `disco` flashes an STM32H745I-DISCO
//! via its ST-LINK mass-storage drive and then tails the serial console.

use std::path::PathBuf;
use std::process::{exit, Command};

enum Run {
    /// Flash over a debug probe (probe-rs) and point at the serial console.
    Probe {
        chip: &'static str,
    },
    Qemu {
        qemu: &'static str,
        args: &'static [&'static str],
    },
    DiscoFlash,
}

struct Platform {
    arch: &'static str,
    package: &'static str,
    target: &'static str,
    run: Run,
}

const PLATFORMS: &[Platform] = &[
    Platform {
        arch: "aarch64",
        package: "qemu-virt-aarch64",
        target: "aarch64-unknown-none",
        run: Run::Qemu {
            qemu: "qemu-system-aarch64",
            args: &["-machine", "virt", "-cpu", "cortex-a53", "-smp", "1", "-m", "512M"],
        },
    },
    Platform {
        arch: "riscv64",
        package: "qemu-virt-riscv64",
        target: "riscv64gc-unknown-none-elf",
        run: Run::Qemu {
            qemu: "qemu-system-riscv64",
            args: &["-machine", "virt", "-smp", "1", "-m", "512M", "-bios", "default"],
        },
    },
    Platform {
        arch: "disco",
        package: "disco-h745",
        target: "thumbv7em-none-eabi",
        run: Run::DiscoFlash,
    },
    Platform {
        arch: "xmc",
        package: "xmc4700-relax",
        target: "thumbv7em-none-eabi",
        run: Run::Probe { chip: "XMC4700-F144x2048" },
    },
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let release = args.iter().any(|a| a == "--release");
    let mut example: Option<String> = None;
    let mut words: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--example" {
            example = Some(it.next().expect("--example needs a name").clone());
        } else if let Some(name) = a.strip_prefix("--example=") {
            example = Some(name.to_string());
        } else if !a.starts_with("--") {
            words.push(a);
        }
    }
    let cmd = words.first().copied().unwrap_or("");
    let arch = words.get(1).copied().unwrap_or("all");
    match &example {
        Some(e) => println!("application: example '{e}'"),
        None => println!("application: application/ (yours)"),
    }

    let selected: Vec<&Platform> = PLATFORMS
        .iter()
        .filter(|p| arch == "all" || p.arch == arch)
        .collect();
    if selected.is_empty() {
        eprintln!("unknown arch '{arch}' (expected aarch64, riscv64, disco or all)");
        exit(2);
    }

    match cmd {
        "build" => {
            for p in &selected {
                build(p, release, &example);
            }
        }
        "run" => {
            if arch == "all" {
                eprintln!("`run` needs a single arch: aarch64, riscv64 or disco");
                exit(2);
            }
            let p = selected[0];
            build(p, release, &example);
            match &p.run {
                Run::Qemu { qemu, args } => run_qemu(p, qemu, args, release),
                Run::DiscoFlash => flash_disco(p, release),
                Run::Probe { chip } => flash_probe(p, release, chip),
            }
        }
        _ => {
            eprintln!("usage: cargo xtask <build|run> <aarch64|riscv64|disco|all> [--release]");
            exit(2);
        }
    }
}

fn elf_path(p: &Platform, release: bool) -> String {
    let profile = if release { "release" } else { "debug" };
    format!("target/{}/{profile}/{}", p.target, p.package)
}

fn build(p: &Platform, release: bool, example: &Option<String>) {
    let mut packages = vec![p.package];
    if matches!(p.run, Run::DiscoFlash) {
        packages.push("disco-h745-cm4"); // both AMP images stay in lockstep
    }
    for package in packages {
        let mut c = Command::new("cargo");
        c.args(["build", "-p", package, "--target", p.target]);
        if let Some(e) = example {
            // Demo instead of the user's app: swap the application feature.
            c.args(["--no-default-features", "-F", "examples"]);
            c.args(["-F", &format!("thyra-examples/{e}")]);
            if matches!(p.run, Run::DiscoFlash) {
                // STM32H7-silicon test benches only exist on the DISCO.
                c.args(["-F", "thyra-examples/stm32h7-bench"]);
            }
        }
        if release {
            c.arg("--release");
        }
        exec(&mut c);
    }
}

/// Flash via probe-rs (J-Link OB / CMSIS-DAP boards) and reset.
fn flash_probe(p: &Platform, release: bool, chip: &str) {
    let elf = elf_path(p, release);
    let mut c = Command::new("probe-rs");
    c.args(["download", "--chip", chip, &elf]);
    println!("+ probe-rs download --chip {chip} {elf}");
    match c.status() {
        Ok(s) if s.success() => {
            let mut r = Command::new("probe-rs");
            r.args(["reset", "--chip", chip]);
            exec(&mut r);
            println!("+ flashed; console: picocom -b 115200 /dev/ttyACM* (J-Link CDC)");
        }
        _ => {
            eprintln!("probe-rs not available or flash failed.");
            eprintln!("install: cargo install probe-rs-tools   (or use SEGGER JLinkExe)");
            eprintln!("image: {elf}");
            exit(1);
        }
    }
}

fn run_qemu(p: &Platform, qemu: &str, args: &[&str], release: bool) {
    println!("+ {qemu} (ctrl-a x to quit)");
    let mut c = Command::new(qemu);
    c.args(args).args(["-nographic", "-kernel", &elf_path(p, release)]);
    exec(&mut c);
}

/// objcopy both kernels to raw images (CM7 → bank 1, CM4 → bank 2), pad,
/// combine, copy onto the ST-LINK drive, tail the console.
fn flash_disco(p: &Platform, release: bool) {
    let cm4_pkg = "disco-h745-cm4"; // built alongside the CM7 image in build()
    let profile = if release { "release" } else { "debug" };
    let objcopy = llvm_tool("llvm-objcopy");
    exec(&mut objcopy_cmd(&objcopy, [
        &elf_path(p, release),
        "-O",
        "binary",
        "target/disco-cm7.bin",
    ]));
    let cm4_elf = format!("target/thumbv7em-none-eabi/{profile}/{cm4_pkg}");
    exec(&mut objcopy_cmd(&objcopy, [
        &cm4_elf,
        "-O",
        "binary",
        "target/disco-cm4.bin",
    ]));

    // Preflight: an image whose .thyra_tasks section is empty will boot to
    // heartbeats and nothing else — catch the "example not linked" trap.
    let mut check = Command::new("sh");
    check.args([
        "-c",
        &format!(
            "size=$(readelf -S {} | grep thyra_tasks | awk '{{print $6}}'); \
             if [ x$size = x000000 ]; then echo 'WARNING: no tasks registered in CM7 image!'; fi",
            elf_path(p, release)
        ),
    ]);
    exec(&mut check);

    let cm7 = std::fs::read("target/disco-cm7.bin").unwrap();
    let cm4 = std::fs::read("target/disco-cm4.bin").unwrap();
    assert!(cm7.len() <= 0x100000, "CM7 image exceeds flash bank 1");
    let mut image = cm7;
    image.resize(0x100000, 0xff); // 0xFF = erased flash, programs as no-op
    image.extend_from_slice(&cm4);
    std::fs::write("target/thyraos-disco.bin", &image).unwrap();
    println!("image: target/thyraos-disco.bin ({} bytes)", image.len());

    // Remount for a fresh view: after a previous flash the ST-LINK drive
    // re-enumerates, and copying into the stale mount silently goes
    // nowhere (the "phantom flash" failure mode).
    let mut remount = Command::new("sh");
    remount.args([
        "-c",
        "udisksctl unmount -b /dev/disk/by-label/DIS_H745XI >/dev/null 2>&1; \
         udisksctl mount -b /dev/disk/by-label/DIS_H745XI >/dev/null 2>&1; true",
    ]);
    exec(&mut remount);
    let Some(drive) = find_disco_drive() else {
        eprintln!("no DIS_H745* drive found under /media — plug in the ST-LINK USB and re-run");
        exit(1);
    };
    println!("+ cp -> {}", drive.display());
    let dest = drive.join("thyraos-disco.bin");
    std::fs::copy("target/thyraos-disco.bin", &dest).unwrap();
    exec(&mut Command::new("sync"));
    // Confirm the programmer consumed the image (it deletes the file when
    // flashing starts); a file still present means the flash didn't happen.
    std::thread::sleep(std::time::Duration::from_secs(6));
    let mut recheck = Command::new("sh");
    recheck.args([
        "-c",
        "udisksctl unmount -b /dev/disk/by-label/DIS_H745XI >/dev/null 2>&1; \
         udisksctl mount -b /dev/disk/by-label/DIS_H745XI >/dev/null 2>&1; true",
    ]);
    exec(&mut recheck);
    if dest.exists() {
        eprintln!("warning: image not consumed by the programmer — flash may not have happened");
    } else {
        println!("+ image consumed: flash confirmed");
    }

    println!("+ waiting for reflash, then tailing /dev/ttyACM0 (10 s)");
    let mut tail = Command::new("sh");
    tail.args([
        "-c",
        "sleep 8 && stty -F /dev/ttyACM0 460800 raw -echo && timeout 10 cat /dev/ttyACM0 || true",
    ]);
    exec(&mut tail);
}

fn objcopy_cmd(tool: &std::path::Path, args: [&str; 4]) -> Command {
    let mut c = Command::new(tool);
    c.args(args);
    c
}

fn find_disco_drive() -> Option<PathBuf> {
    let media = PathBuf::from("/media").join(std::env::var("USER").ok()?);
    for entry in std::fs::read_dir(media).ok()? {
        let path = entry.ok()?.path();
        if path
            .file_name()?
            .to_string_lossy()
            .starts_with("DIS_H745")
        {
            return Some(path);
        }
    }
    None
}

fn llvm_tool(name: &str) -> PathBuf {
    let sysroot = String::from_utf8(
        Command::new("rustc")
            .args(["--print", "sysroot"])
            .output()
            .expect("rustc --print sysroot")
            .stdout,
    )
    .unwrap();
    let host = "x86_64-unknown-linux-gnu";
    PathBuf::from(sysroot.trim())
        .join("lib/rustlib")
        .join(host)
        .join("bin")
        .join(name)
}

fn exec(c: &mut Command) {
    let pretty = format!("{c:?}").replace('"', "");
    println!("+ {pretty}");
    match c.status() {
        Ok(s) if s.success() => {}
        Ok(s) => exit(s.code().unwrap_or(1)),
        Err(e) => {
            eprintln!("failed to launch {pretty}: {e}");
            exit(1);
        }
    }
}
