//! Build/run automation:
//! `cargo xtask <build|run|test> <aarch64|riscv64|disco|duos|pico|t3|xmc|maix|all>
//!     [--release] [--example NAME]`
//!
//! By default the image boots to the shell; `--example NAME` adds a
//! project from `projects/examples` instead (a feature switch on
//! the platform build; no other machinery).
//!
//! QEMU platforms boot in the emulator; the hardware targets load over
//! whatever the board offers: ST-LINK mass storage (`disco`), U-Boot
//! Y-modem (`duos`, `pico`, `t3`), a debug probe (`xmc`), or the K210
//! ISP (`maix`), or the FPGA's SPI flash (`icesugar`), each tailing the
//! serial console afterwards.

mod tapp;

use std::path::PathBuf;
use std::process::{exit, Command};

enum Run {
    /// No debug probe: hand the image to the board's own bootloader over
    /// the serial console (U-Boot Y-modem), falling back to just building
    /// the image if no console is attached.
    UBoot {
        load_addr: &'static str,
        /// Where `cargo xtask install` leaves the image so the board
        /// boots it with no host attached. `None` means no home for it
        /// has been verified on this board yet.
        install: Option<Install>,
    },
    /// Flash over a debug probe (J-Link, else probe-rs).
    Probe {
        chip: &'static str,
        jlink_device: &'static str,
        load_addr: &'static str,
        /// SWD clock for probe-rs in kHz, 0 for probe-rs's default.
        /// The MCXN947 sleeping on its PLL at over-drive answers a
        /// fast SWD clock with access-port FAULTs: downloads fail and
        /// a reset that errors leaves the board booting silent
        /// (measured 2026-09-08: 200 kHz clean every time, 500 kHz
        /// mostly, 1 MHz one boot in three broken, the probe's
        /// default worse). Downloads run at this speed; resets always
        /// at 200 kHz.
        speed_khz: u32,
        /// A second image flashed to a peer core: (cargo package,
        /// J-Link device, load address). The nRF5340 network core
        /// lives behind its own debug AP at its own flash base.
        peer: Option<(&'static str, &'static str, &'static str)>,
        /// The on-board probe's USB vendor and product id, so probe-rs
        /// is told which probe when two boards are plugged in, and the
        /// console is picked by that probe's serial (the CDC port
        /// carries it in its name). Empty when a board's probe is not
        /// used through probe-rs.
        usb: &'static str,
    },
    Qemu {
        qemu: &'static str,
        args: &'static [&'static str],
        /// Boot the objcopy'd raw image instead of the ELF. QEMU only
        /// follows the Linux boot protocol (DTB address in x0) for raw
        /// aarch64 images; ELFs boot with x0 undefined.
        raw: bool,
    },
    DiscoFlash,
    /// kflash's K210 ISP, straight into SRAM (the SPI flash and its
    /// stock firmware stay untouched). The board's USB bridge presents
    /// two ports, and ISP entry only works while the FIRST is held
    /// open by some process; kflash then talks on the second, which is
    /// also the console. See bsp/maix-amigo/README.md.
    Kflash,
    /// openFPGALoader into the SPI flash behind an FPGA, at `offset`,
    /// over the board's CMSIS-DAP probe (`usb`, vendor:product). The
    /// FPGA reconfigures from flash when the write is done, and the
    /// soft core resets into the image there: there is no loader on
    /// the board to hand it to, nor one needed. The bitstream below the
    /// offset is the gateware's (`lattice/soc`, `make flash`).
    SpiFlash { offset: &'static str, usb: &'static str },
}

/// The resting place of an installed image: the FAT volume U-Boot
/// writes it to, and the filename the board's `bootcmd` loads.
#[derive(Clone, Copy)]
struct Install {
    /// Interface and partition exactly as `fatwrite` spells them.
    volume: &'static str,
    file: &'static str,
}

struct Platform {
    arch: &'static str,
    /// The image crate for the chip's boot core (`soc/<chip>/<core>`).
    package: &'static str,
    /// The board directory under `bsp/`, the image crates' board
    /// feature and the tree the board crate compiles.
    board: &'static str,
    target: &'static str,
    run: Run,
    /// Example features this board can satisfy: silicon test benches and
    /// the `led`/`button` commands, which need devices the board actually
    /// declares. Listing them per board beats guessing from the run mode.
    example_features: &'static [&'static str],
    /// Console rate for chainloading and driving the shell (the DISCO
    /// and T3 run 460800; everything else 115200).
    console_baud: u32,
    /// Whether this board runs loadable programs at all. False for a
    /// part too small to hold one: the app pool's block is 16 KiB, and
    /// there are boards here with 8 KiB of RAM in total. Such a board
    /// builds no TAP2 images and is offered none.
    loads_apps: bool,
    /// Whether ThyraOS's `reboot` gets this board back to U-Boot.
    /// False on the Duo S: the SG2000's OpenSBI build has no SRST
    /// extension, so `reboot` prints that it cannot and parks the
    /// core. Sending it there does not recover the board, it bricks
    /// the session until someone cuts power.
    soft_reboot: bool,
    /// Build this platform in release whatever the command line says:
    /// the LPC55S69 carries two kernels in 640 KiB of flash, and the
    /// examples shell image alone is 636 KiB unoptimised (247 KiB in
    /// release, which keeps symbols).
    always_release: bool,
}

const PLATFORMS: &[Platform] = &[
    Platform {
        arch: "aarch64",
        package: "qemu-virt-aarch64-cpu",
        board: "qemu-virt-aarch64",
        target: "aarch64-unknown-none",
        run: Run::Qemu {
            qemu: "qemu-system-aarch64",
            args: &["-machine", "virt", "-cpu", "cortex-a53", "-smp", "4", "-m", "512M"],
            raw: true,
        },
        console_baud: 115200,
        loads_apps: true,
        soft_reboot: true,
        always_release: false,
        example_features: &[],
    },
    Platform {
        arch: "riscv64",
        package: "qemu-virt-riscv64-cpu",
        board: "qemu-virt-riscv64",
        target: "riscv64gc-unknown-none-elf",
        run: Run::Qemu {
            qemu: "qemu-system-riscv64",
            args: &["-machine", "virt", "-smp", "1", "-m", "512M", "-bios", "default"],
            // OpenSBI passes the DTB in a1 regardless of image format.
            raw: false,
        },
        console_baud: 115200,
        loads_apps: true,
        soft_reboot: true,
        always_release: false,
        example_features: &[],
    },
    Platform {
        arch: "disco",
        package: "stm32h745-m7",
        board: "stm32h745i-disco",
        target: "thumbv7em-none-eabi",
        run: Run::DiscoFlash,
        console_baud: 460800,
        loads_apps: true,
        soft_reboot: true,
        always_release: false,
        example_features: &["stm32h7-bench", "board-devices"],
    },
    Platform {
        arch: "duos",
        package: "sg2000-c906",
        board: "milkv-duos",
        target: "riscv64gc-unknown-none-elf",
        run: Run::UBoot { load_addr: "0x80200000", install: None },
        // No user LEDs/buttons declared yet, and no SG2000 driver bench.
        console_baud: 115200,
        loads_apps: true,
        soft_reboot: false,
        always_release: false,
        example_features: &[],
    },
    Platform {
        arch: "pico",
        package: "imx7d-a7",
        board: "pico-pi-imx7",
        target: "armv7a-none-eabi",
        run: Run::UBoot {
            load_addr: "0x80800000",
            // The eMMC's only partition, and the name the board's saved
            // `bootcmd` fatloads. U-Boot itself lives in raw sectors
            // below it, outside any filesystem, so writing here cannot
            // touch the bootloader.
            install: Some(Install { volume: "mmc 0:1", file: "thyra.bin" }),
        },
        console_baud: 115200,
        loads_apps: true,
        soft_reboot: true,
        always_release: false,
        example_features: &[],
    },
    Platform {
        arch: "t3",
        package: "rtd1619b-a55",
        board: "xpressreal-t3",
        target: "aarch64-unknown-none",
        run: Run::UBoot { load_addr: "0x10000000", install: None },
        console_baud: 460800,
        loads_apps: true,
        soft_reboot: true,
        always_release: false,
        example_features: &["rtd16xx-bench", "board-devices"],
    },
    Platform {
        arch: "maix",
        package: "k210-cpu",
        board: "maix-amigo",
        target: "riscv64gc-unknown-none-elf",
        run: Run::Kflash,
        console_baud: 115200,
        loads_apps: true,
        // `reboot` works (sysctl soft reset) but lands in the stock
        // flash firmware, not U-Boot; only the UBoot run mode reads
        // this flag, and kflash resets the board itself anyway.
        soft_reboot: true,
        always_release: false,
        example_features: &[],
    },
    Platform {
        // The ThyraOS SoC (LiteX VexRiscv, RV32IMAC) on the iCESugar
        // Pro's ECP5. No loadable programs yet: the loader relocates
        // for arm, aarch64 and riscv64 only.
        arch: "icesugar",
        package: "thyrasoc-ecp5-cpu",
        board: "icesugar-pro",
        target: "riscv32imac-unknown-none-elf",
        run: Run::SpiFlash { offset: "0x100000", usb: "1d50:602b" },
        console_baud: 115200,
        loads_apps: false,
        soft_reboot: true,
        always_release: false,
        example_features: &[],
    },
    Platform {
        arch: "thingy",
        package: "nrf5340-app",
        board: "thingy53",
        target: "thumbv8m.main-none-eabi",
        run: Run::Probe {
            chip: "nRF5340_xxAA",
            jlink_device: "NRF5340_XXAA_APP",
            load_addr: "0x0",
            speed_khz: 0,
            peer: Some(("nrf5340-net", "NRF5340_XXAA_NET", "0x01000000")),
            usb: "",
        },
        console_baud: 0, // console is RTT, not a UART
        loads_apps: true,
        soft_reboot: true,
        always_release: false,
        example_features: &["nrf53-bench", "board-devices"],
    },
    Platform {
        arch: "xmc",
        package: "xmc4700-m4",
        board: "xmc4700-relax",
        target: "thumbv7em-none-eabi",
        run: Run::Probe {
            chip: "XMC4700-F144x2048",
            jlink_device: "XMC4700-2048",
            // Uncached flash alias; the cached alias is not programmable.
            load_addr: "0x0C000000",
            speed_khz: 0,
            peer: None,
            usb: "",
        },
        console_baud: 115200,
        loads_apps: true,
        soft_reboot: true,
        always_release: false,
        example_features: &["xmc4-bench", "board-devices"],
    },
    Platform {
        // The STEVAL-FKI433V2 radio board on a NUCLEO-L053R8, which is
        // where its MCU, probe and console come from. `always_release`
        // is on because it has to be: 64 kB of flash does not hold an
        // unoptimized build of this image, which went 2.9 kB over when
        // the HomeLink remote landed. Release is 25 kB, so the room is
        // in the optimizer rather than the part.
        arch: "l053",
        package: "stm32l053-cpu",
        board: "steval-fki433v2",
        target: "thumbv6m-none-eabi",
        run: Run::Probe {
            chip: "STM32L053R8",
            jlink_device: "STM32L053R8",
            load_addr: "0x08000000",
            speed_khz: 0,
            peer: None,
            usb: "0483:374b",
        },
        console_baud: 115200,
        loads_apps: false,
        soft_reboot: true,
        always_release: true,
        example_features: &[],
    },
    Platform {
        arch: "lpc",
        package: "lpc55s69-core0",
        board: "lpcxpresso55s69",
        target: "thumbv8m.main-none-eabi",
        run: Run::Probe {
            chip: "LPC55S69JBD100",
            jlink_device: "LPC55S69_M33_0",
            load_addr: "0x00000000",
            speed_khz: 0,
            peer: Some(("lpc55s69-core1", "LPC55S69_M33_1", "0x00050000")),
            usb: "1fc9:0090",
        },
        console_baud: 115200,
        loads_apps: true,
        soft_reboot: true,
        always_release: true,
        example_features: &["lpc55-bench", "board-devices"],
    },
    Platform {
        arch: "mcxn",
        package: "mcxn947-core0",
        board: "frdm-mcxn947",
        target: "thumbv8m.main-none-eabi",
        run: Run::Probe {
            chip: "MCXN947",
            jlink_device: "MCXN947_M33_0",
            load_addr: "0x00000000",
            speed_khz: 500,
            peer: Some(("mcxn947-core1", "MCXN947_M33_1", "0x00100000")),
            usb: "1fc9:0143",
        },
        console_baud: 115200,
        loads_apps: true,
        soft_reboot: true,
        always_release: false,
        example_features: &["mcxn-bench", "board-devices"],
    },
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let release = args.iter().any(|a| a == "--release");
    let mut example: Option<String> = None;
    let board_app = args.iter().any(|a| a == "--board-app");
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
    match (&example, board_app) {
        (_, true) => println!("image: the board showcase app"),
        (Some(e), _) => println!("image: example '{e}'"),
        (None, _) => println!("image: the shell (no example)"),
    }

    let selected: Vec<&Platform> = PLATFORMS
        .iter()
        .filter(|p| arch == "all" || p.arch == arch)
        .collect();
    if selected.is_empty() {
        eprintln!(
            "unknown arch '{arch}' (expected aarch64, riscv64, disco, duos, pico, t3, xmc, thingy, maix, icesugar, l053 or all)"
        );
        exit(2);
    }

    match cmd {
        "build" => {
            for p in &selected {
                let release = release || p.always_release;
                build(p, release, &example, board_app);
            }
        }
        // Put the programs on the board over its console, from here.
        // The image does not carry them: a base OS and its programs are
        // separate things, and this is the seam between them.
        "apps" => {
            if arch == "all" {
                eprintln!("`apps` needs a single board");
                exit(2);
            }
            let p = selected[0];
            push_apps(p, release || p.always_release);
        }
        // Turn the kept measurements into one table across every board
        // that has ever been measured. Reads files, touches no hardware.
        "report" => {
            write_report();
        }
        "test" => {
            let mut rows: Vec<(&str, String)> = Vec::new();
            for p in &selected {
                println!("\n==== testing {} ====", p.arch);
                rows.push((p.arch, test_platform(p, release || p.always_release)));
            }
            println!("\n==== suite matrix ====");
            let mut bad = false;
            for (arch, outcome) in &rows {
                println!("  {arch:10} {outcome}");
                bad |= outcome.starts_with("FAIL");
            }
            if bad {
                exit(1);
            }
        }
        "run" => {
            if arch == "all" {
                eprintln!("`run` needs a single arch: aarch64, riscv64 or disco");
                exit(2);
            }
            let p = selected[0];
            let release = release || p.always_release;
            build(p, release, &example, board_app);
            match &p.run {
                Run::Qemu { qemu, args, raw } => run_qemu(p, qemu, args, *raw, release),
                Run::DiscoFlash => flash_disco(p, release),
                Run::Probe { chip, jlink_device, load_addr, peer, .. } => {
                    flash_probe(p, release, chip, jlink_device, load_addr, *peer)
                }
                Run::UBoot { load_addr, .. } => uboot_load(p, release, load_addr),
                Run::Kflash => match kflash_load(p, release) {
                    Ok(console) => tail_console(&console, p.console_baud, 0, 12),
                    Err(e) => {
                        eprintln!("kflash load failed: {e}");
                        exit(1);
                    }
                },
                Run::SpiFlash { offset, usb } => match spiflash_load(p, release, offset, usb) {
                    Ok(console) => tail_console(&console, p.console_baud, 0, 12),
                    Err(e) => {
                        eprintln!("SPI flash write failed: {e}");
                        exit(1);
                    }
                },
            }
        }
        "install" => {
            if arch == "all" {
                eprintln!("`install` needs a single arch");
                exit(2);
            }
            let p = selected[0];
            let release = release || p.always_release;
            match &p.run {
                Run::UBoot { load_addr, install: Some(inst) } => {
                    build(p, release, &example, board_app);
                    uboot_install(p, release, load_addr, inst);
                }
                _ => {
                    eprintln!(
                        "`install` needs a board with a verified storage home; \
                         {} has none (try `run`)",
                        p.arch
                    );
                    exit(2);
                }
            }
        }
        _ => {
            eprintln!(
                "usage: cargo xtask <build|run|install|test|apps|report> \
                 <aarch64|riscv64|disco|pico|...|all> [--release]"
            );
            exit(2);
        }
    }
}

fn elf_path(p: &Platform, release: bool) -> String {
    let profile = if release { "release" } else { "debug" };
    format!("target/{}/{profile}/{}", p.target, p.package)
}

/// Build one loadable app for this target and convert it to a TAP2 image;
/// returns the absolute path for the kernel image to embed.
/// Every program, as (crate, name).
///
/// Adding one is adding a line here and a directory under `apps/`.
/// They are built for a board but not built INTO it: `cargo xtask apps
/// <board>` sends them to its `/bin` over the console. A base OS and
/// the programs that run on it are separate things, and an image that
/// carried them would carry them twice over, once in its own flash and
/// again on the volume.
const ROM_APPS: [(&str, &str); 8] = [
    ("hello-app", "hello"),
    ("top-app", "top"),
    ("echo-app", "echo"),
    ("led-app", "led"),
    ("uptime-app", "uptime"),
    ("ps-app", "ps"),
    ("stacks-app", "stacks"),
    ("kill-app", "kill"),
];

/// Build every [`ROM_APPS`] entry into one directory and return it.
fn build_tapps(p: &Platform, release: bool) -> PathBuf {
    let dir = PathBuf::from(format!("target/tapps-{}", p.arch));
    // Cleared first: a program removed from the list should leave the
    // image, not linger because its file is still on disk.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create tapp staging dir");
    for (package, stem) in ROM_APPS {
        let blob = build_tapp(p, release, package, stem);
        std::fs::copy(&blob, dir.join(stem)).expect("stage tapp");
    }
    std::fs::canonicalize(&dir).expect("canonicalize tapp dir")
}

fn build_tapp(p: &Platform, release: bool, package: &str, stem: &str) -> PathBuf {
    let _ = release;
    let mut c = Command::new("cargo");
    // Apps are leaf artifacts and must fit small loader pools: always
    // optimized, whatever profile the kernel uses.
    c.args(["build", "-p", package, "--target", p.target, "--release"]);
    // Base-0 link with relocations preserved; applies only to this
    // cargo invocation (the app + thyra-api).
    c.env(
        "RUSTFLAGS",
        "-C link-arg=-Tapps/tapp.ld -C link-arg=--emit-relocs -C relocation-model=static",
    );
    exec(&mut c);
    let elf = std::fs::read(format!("target/{}/release/{package}", p.target))
        .expect("read app ELF");
    let blob = tapp::convert(&elf, 4096, thyra_api::API_VERSION).unwrap_or_else(|e| {
        eprintln!("tapp conversion failed: {e}");
        exit(1);
    });
    // No extension, matching how apps live on device: the loader (and
    // the user) identify them by content and name, never by suffix.
    let out = PathBuf::from(format!("target/{stem}-{}", p.arch));
    std::fs::write(&out, &blob).expect("write tapp");
    println!("+ {} ({} bytes)", out.display(), blob.len());
    std::fs::canonicalize(out).expect("canonicalize tapp path")
}

fn build(p: &Platform, release: bool, example: &Option<String>, board_app: bool) {
    // Built, and built in only where the board asked for it. A board
    // with storage gets its programs from `cargo xtask apps <board>`;
    // a board with none says `thyra,romdisk` in its tree and carries
    // the same filesystem, read-only, in its own flash.
    //
    // The suite embeds a single app of its own either way, to exercise
    // the loader on a board that has neither.
    // A board that runs no programs builds none: they would not fit in
    // it, and the app crates do not even compile for every target one
    // of those boards might be (ARMv6-M has no atomic read-modify-write
    // for the app ABI to use).
    let tapp_dir = if p.loads_apps {
        build_tapps(p, release)
    } else {
        PathBuf::from(format!("target/tapps-{}", p.arch))
    };
    // A board that builds no programs embeds the empty one, which the
    // suite reports as a skipped loader case.
    let hello_tapp = if p.loads_apps {
        tapp_dir.join("hello")
    } else {
        std::fs::canonicalize("os/platform/empty.tapp").expect("os/platform/empty.tapp")
    };
    let romdisk = if board_wants_romdisk(p) {
        let img = build_romdisk(&tapp_dir);
        let path = PathBuf::from(format!("target/romdisk-{}.img", p.arch));
        std::fs::write(&path, &img).expect("write romdisk image");
        Some(std::fs::canonicalize(&path).expect("romdisk path"))
    } else {
        None
    };
    let mut packages = vec![p.package];
    if matches!(p.run, Run::DiscoFlash) {
        packages.push("stm32h745-m4"); // both AMP images stay in lockstep
    }
    if let Run::Probe { peer: Some((net_pkg, ..)), .. } = p.run {
        packages.push(net_pkg); // nRF5340 network core, same target triple
    }
    // The pico's Cortex-M4 kernel builds first (its own target triple)
    // and rides inside the A7 image, which copies it to DDR and starts
    // it through the SRC at runtime.
    let m4_image = if p.arch == "pico" {
        let mut c = Command::new("cargo");
        c.env("THYRA_TAPP", &hello_tapp);
        if let Some(img) = &romdisk {
            c.env("THYRA_ROMDISK", img);
        }
        c.args(["build", "-p", "imx7d-m4", "--target", "thumbv7em-none-eabi", "-F", p.board]);
        if let Some(e) = example {
            c.args(["--no-default-features", "-F", "examples"]);
            c.args(["-F", &format!("thyra-examples/{e}")]);
        }
        if release {
            c.arg("--release");
        }
        exec(&mut c);
        let profile = if release { "release" } else { "debug" };
        let elf = format!("target/thumbv7em-none-eabi/{profile}/imx7d-m4");
        let bin = "target/pico-m4.bin".to_string();
        exec(&mut objcopy_cmd(&llvm_tool("llvm-objcopy"), [&elf, "-O", "binary", &bin]));
        Some(std::fs::canonicalize(&bin).expect("m4 image path"))
    } else {
        None
    };
    let peer_pkg = if let Run::Probe { peer: Some((np, ..)), .. } = p.run { Some(np) } else { None };
    for package in packages {
        let mut c = Command::new("cargo");
        c.env("THYRA_TAPP", &hello_tapp);
        if let Some(img) = &romdisk {
            c.env("THYRA_ROMDISK", img);
        }
        if let Some(m4) = &m4_image {
            c.env("THYRA_M4_IMAGE", m4);
        }
        c.args(["build", "-p", package, "--target", p.target]);
        // The board, as the image crate's feature of that name: an
        // image is per chip and the board is chosen here.
        c.args(["-F", p.board]);
        // The peer (nRF5340 net core) runs no example: it is a minimal
        // radio image, not a shell host.
        if board_app && Some(package) != peer_pkg {
            // The board's showcase app instead of the base shell image.
            c.args(["--no-default-features", "-F", "board-app", "-F", p.board]);
        } else if let (Some(e), false) = (example, Some(package) == peer_pkg) {
            // A named example instead of the base shell image.
            c.args(["--no-default-features", "-F", "examples", "-F", p.board]);
            c.args(["-F", &format!("thyra-examples/{e}")]);
            for f in p.example_features {
                c.args(["-F", &format!("thyra-examples/{f}")]);
            }
        }
        if release {
            c.arg("--release");
        }
        exec(&mut c);
    }
}

/// Flash over a SEGGER J-Link (SWD), falling back to probe-rs.
///
/// J-Link first because probe-rs cannot attach to an XMC with erased
/// flash: its attach sequence breakpoints the reset vector, which reads
/// 0xFFFFFFFF on a blank device and is rejected as out of range.
fn flash_probe(
    p: &Platform,
    release: bool,
    chip: &str,
    jlink_device: &str,
    load_addr: &str,
    peer: Option<(&str, &str, &str)>,
) {
    // Flash the peer core first (the nRF5340 net core), so when the
    // application core boots and releases it, its image is already home.
    if let Some((net_pkg, net_device, net_addr)) = peer {
        let net_elf = format!("target/{}/{}/{net_pkg}", p.target, if release { "release" } else { "debug" });
        if !jlink_loadbin(&net_elf, net_device, net_addr, false) {
            // No J-Link: probe-rs takes the ELF, whose addresses say
            // where it goes (the LPC's second core, behind CMSIS-DAP).
            eprintln!("J-Link unavailable for the peer image; trying probe-rs...");
            let mut c = probe_rs(p);
            c.args(["download", "--chip", chip, &net_elf]);
            if !matches!(c.status(), Ok(s) if s.success()) {
                eprintln!("peer-core flash failed");
                exit(1);
            }
        }
    }
    if !try_flash_probe(p, release, chip, jlink_device, load_addr) {
        exit(1);
    }
}

/// objcopy an ELF and load it over J-Link at `addr`; `run` resets and
/// starts the core afterward. Returns whether J-Link reported success.
fn jlink_loadbin(elf: &str, jlink_device: &str, load_addr: &str, run: bool) -> bool {
    let bin = format!("{elf}.bin");
    exec(&mut objcopy_cmd(&llvm_tool("llvm-objcopy"), [elf, "-O", "binary", &bin]));
    let script = format!("target/jlink-{jlink_device}.jlink");
    let tail = if run { "r
g
" } else { "" };
    std::fs::write(&script, format!("h
loadbin {bin} {load_addr}
{tail}qc
")).unwrap();
    let jlink = jlink_path();
    let mut c = Command::new(&jlink);
    c.args([
        "-NoGui", "1", "-device", jlink_device, "-if", "SWD", "-speed", "4000",
        "-autoconnect", "1", "-CommandFile", &script,
    ]);
    println!("+ {} -device {jlink_device} (loadbin {bin} @ {load_addr})", jlink.display());
    let flashed = matches!(c.output(), Ok(o) if String::from_utf8_lossy(&o.stdout).contains("O.K."));
    if flashed && run {
        jlink_ensure_running(jlink_device);
    }
    flashed
}

/// Reset and start the core after a flash, then PROVE it runs. The
/// scripted `g` (and sometimes `r` itself) is quietly unreliable: an
/// afternoon once went to a board that "ran" every flash while its
/// core sat halted, resuming the stale pre-flash image when poked.
/// So: explicit reset, explicit C_HALT clear via DHCSR (the sequence
/// that demonstrably works on this J-Link), then read DHCSR back and
/// insist S_HALT is gone.
fn jlink_ensure_running(jlink_device: &str) -> bool {
    fn run(jlink_device: &str, body: &str) -> Option<u32> {
        let script = format!("target/jlink-verify-{jlink_device}.jlink");
        std::fs::write(&script, format!("{body}sleep 200\nmem32 0xE000EDF0 1\nqc\n")).ok()?;
        let out = Command::new(jlink_path())
            .args([
                "-NoGui", "1", "-device", jlink_device, "-if", "SWD", "-speed", "4000",
                "-autoconnect", "1", "-CommandFile", &script,
            ])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let line = text.lines().find(|l| l.starts_with("E000EDF0 = "))?;
        u32::from_str_radix(line.split('=').nth(1)?.trim(), 16).ok()
    }
    const S_HALT: u32 = 1 << 17;
    // Reset (halts at the reset vector on this probe), then clear
    // C_HALT with the debug key so execution starts from the fresh
    // image's entry, not from wherever the old world stopped.
    match run(jlink_device, "r\nsleep 100\nw4 0xE000EDF0 0xA05F0000\n") {
        Some(v) if v & S_HALT == 0 => true,
        Some(_) => {
            eprintln!("! core STILL halted after reset+resume; power-cycle the board");
            false
        }
        None => {
            eprintln!("! could not verify the core is running (DHCSR unreadable)");
            false
        }
    }
}

/// Like [`flash_probe`], but reports failure instead of exiting: the
/// test matrix records an absent board as SKIP and moves on.
/// A probe-rs command with the board's SWD clock, when it names one
/// (`PROBE_RS_SPEED` is probe-rs's own environment knob).
fn probe_rs(p: &Platform) -> Command {
    let mut c = Command::new("probe-rs");
    if let Run::Probe { speed_khz, usb, .. } = p.run {
        if speed_khz != 0 {
            c.env("PROBE_RS_SPEED", speed_khz.to_string());
        }
        if !usb.is_empty() {
            c.env("PROBE_RS_PROBE", usb);
        }
    }
    c
}

/// The serial of this board's probe, from `probe-rs list`, so its
/// console can be told from another board's: a line such as
/// `[1]: LPC-LINK2 CMSIS-DAP V5.224 -- 1fc9:0090-0:JQARCQEQ (CMSIS-DAP)`
/// names the port `/dev/cu.usbmodemJQARCQEQ2`.
fn probe_serial(p: &Platform) -> Option<String> {
    let Run::Probe { usb, .. } = p.run else { return None };
    if usb.is_empty() {
        return None;
    }
    let out = Command::new("probe-rs").arg("list").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains(usb))?;
    let after = line.split(usb).nth(1)?;
    let serial = after.trim_start_matches(['-', '0', ':']).split_whitespace().next()?;
    (!serial.is_empty()).then(|| serial.to_string())
}

/// What USB device is behind a tty, as (vendor id, serial), read from
/// sysfs.
///
/// Linux names CDC-ACM ports in plug order, so the number says nothing
/// about which board it is: a second USB-serial adapter takes
/// `ttyACM0..3` and leaves the probe at `ttyACM4`. The device behind
/// the port is what identifies it. `/sys/class/tty/<n>/device` is the
/// interface; its parent carries the descriptors.
#[cfg(target_os = "linux")]
fn tty_usb_id(tty: &str) -> Option<(String, String)> {
    let name = tty.rsplit('/').next()?;
    let base = format!("/sys/class/tty/{name}/device/..");
    let read = |f: &str| std::fs::read_to_string(format!("{base}/{f}")).ok();
    let vendor = read("idVendor")?.trim().to_ascii_lowercase();
    let serial = read("serial").unwrap_or_default().trim().to_string();
    Some((vendor, serial))
}

/// Every serial port that exists, on a host without Linux's sysfs: the
/// USB-serial call-out devices by name. Its callers branch on
/// `cfg!(target_os = "macos")` at run time, so this must exist (and
/// compile) everywhere even where that branch never reaches it.
#[cfg(not(target_os = "linux"))]
fn serial_ttys() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir("/dev")
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n.starts_with("cu.usbmodem") || n.starts_with("cu.usbserial"))
                .map(|n| format!("/dev/{n}"))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Every serial port that exists, rather than the first four of each
/// name.
#[cfg(target_os = "linux")]
fn serial_ttys() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("ttyACM") || n.starts_with("ttyUSB"))
        .map(|n| format!("/dev/{n}"))
        .collect();
    // Numeric within a family, so ttyACM10 sorts after ttyACM9.
    v.sort_by_key(|t| {
        let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
        (t.contains("ttyUSB"), digits.parse::<u32>().unwrap_or(0))
    });
    v
}

/// Put the tty of this board's probe first among `candidates`.
///
/// The probe's own serial decides it when sysfs knows it; failing that,
/// an ST-LINK's vendor id is still a better guess than port order.
/// `THYRA_CONSOLE` overrides the lot, for a board behind an adapter
/// that claims neither.
fn prefer_probe_tty(p: &Platform, candidates: &mut Vec<String>) {
    if let Ok(forced) = std::env::var("THYRA_CONSOLE") {
        if !forced.is_empty() {
            *candidates = vec![forced];
            return;
        }
    }
    let serial = probe_serial(p);
    #[cfg(target_os = "linux")]
    {
        let ranked = |t: &String| -> u8 {
            match tty_usb_id(t) {
                // The probe this board is flashed through.
                Some((_, s)) if serial.as_deref() == Some(s.as_str()) && !s.is_empty() => 0,
                // Some ST probe, at least.
                Some((v, _)) if v == "0483" => 1,
                _ => 2,
            }
        };
        candidates.sort_by_key(ranked);
        if candidates.first().map(ranked) == Some(0) {
            candidates.truncate(1);
        }
        return;
    }
    #[cfg(not(target_os = "linux"))]
    if let Some(serial) = serial {
        candidates.sort_by_key(|t| !t.contains(&serial));
        if let Some(first) = candidates.first() {
            if first.contains(&serial) {
                candidates.truncate(1);
            }
        }
    }
}

fn try_flash_probe(p: &Platform, release: bool, chip: &str, jlink_device: &str, load_addr: &str) -> bool {
    let elf = elf_path(p, release);
    let bin = format!("{elf}.bin");
    exec(&mut objcopy_cmd(
        &llvm_tool("llvm-objcopy"),
        [&elf, "-O", "binary", &bin],
    ));

    let script = "target/jlink-flash.jlink";
    std::fs::write(
        script,
        format!("h\nloadbin {bin} {load_addr}\nr\ng\nqc\n"),
    )
    .unwrap();

    let jlink = jlink_path();
    let mut c = Command::new(&jlink);
    c.args([
        "-NoGui", "1", "-device", jlink_device, "-if", "SWD", "-speed", "4000",
        "-autoconnect", "1", "-CommandFile", script,
    ]);
    println!("+ {} -device {jlink_device} (loadbin {bin} @ {load_addr})", jlink.display());
    match c.output() {
        Ok(o) if String::from_utf8_lossy(&o.stdout).matches("O.K.").count() >= 2 => {
            let running = jlink_ensure_running(jlink_device);
            println!(
                "+ flashed and {}; console: picocom -b 115200 /dev/ttyACM<n> (J-Link CDC)",
                if running { "running (core verified)" } else { "flashed, core NOT verified" }
            );
            return true;
        }
        _ => eprintln!("J-Link flashing unavailable; trying probe-rs..."),
    }

    let mut c = probe_rs(p);
    // `--reset`: without it probe-rs leaves the core wherever its flash
    // loader stopped, and the board looks dead until something resets
    // it (a day lost to that on the MCXN947, 2026-09-09).
    c.args(["download", "--reset", "--chip", chip, &elf]);
    match c.status() {
        Ok(s) if s.success() => {
            // The download's reset has run the image. On a board that
            // names an SWD speed a separate reset is where the MCU-Link
            // wedges (a failed reset there took the probe down twice,
            // replug required), so none is issued.
            if matches!(p.run, Run::Probe { speed_khz, .. } if speed_khz != 0) {
                return true;
            }
            // A reset that errors can leave the board booting silent,
            // and the next attempt goes through, so a failed reset is
            // retried rather than reported.
            for attempt in 1..=3 {
                let mut r = probe_rs(p);
                // Resets are the fragile step on a board that names a
                // speed: 200 kHz was the one setting never seen to
                // fail, and a reset is short whatever the clock.
                if matches!(p.run, Run::Probe { speed_khz, .. } if speed_khz != 0) {
                    r.env("PROBE_RS_SPEED", "200");
                }
                r.args(["reset", "--chip", chip]);
                println!("+ probe-rs reset --chip {chip}");
                if matches!(r.status(), Ok(s) if s.success()) {
                    break;
                }
                eprintln!("probe-rs reset failed (attempt {attempt} of 3)");
            }
        }
        _ => {
            eprintln!("no working flasher. Install SEGGER J-Link tools or probe-rs-tools.");
            eprintln!("image: {elf} (raw: {bin})");
            return false;
        }
    }
    true
}

/// Build the raw image and, if a serial console is attached, push it
/// straight into the board's RAM through U-Boot; no SD card shuffling.
///
/// Sequence: interrupt autoboot, `loady <addr>`, Y-modem the image, `go`.
/// Set `THYRA_DUOS_TTY` to pick a port explicitly.
fn uboot_load(p: &Platform, release: bool, load_addr: &str) {
    let elf = elf_path(p, release);
    let bin = format!("target/{}.bin", p.package);
    exec(&mut objcopy_cmd(
        &llvm_tool("llvm-objcopy"),
        [&elf, "-O", "binary", &bin],
    ));
    let image = std::fs::read(&bin).expect("read image");
    println!("image: {bin} ({} bytes), load at {load_addr}", image.len());

    let Some(tty) = console_port() else {
        println!("no serial console found (set THYRA_DUOS_TTY). To load by hand:");
        println!("    fatload mmc 0:1 {load_addr} {}.bin", p.package);
        println!("    go {load_addr}");
        return;
    };
    demand_exclusive_console(&tty);
    println!("+ console {tty} @{}, interrupting U-Boot", p.console_baud);

    let flag = if cfg!(target_os = "macos") { "-f" } else { "-F" };
    let mut stty = Command::new("stty");
    // min 0 / time 5: reads return after 0.5 s of silence, so every
    // wait_for deadline actually fires instead of blocking forever on
    // a bootloader that is not answering.
    stty.args([flag, &tty, &p.console_baud.to_string(), "raw", "-echo", "min", "0", "time", "5"]);
    exec(&mut stty);

    // `loady` leaves the image in the D-cache; it must reach DRAM before
    // we branch to it, and stale instruction lines must go. Flush rather
    // than `dcache off`, which also clears SCTLR.M: with the MMU off all
    // memory is Strongly-Ordered, where LDREX/STREX never succeed.
    let mut after: Vec<String> = if p.target.starts_with("armv7a") {
        vec!["dcache flush".into(), "icache off".into()]
    } else {
        Vec::new()
    };
    after.push(format!("go {load_addr}"));

    match ymodem_to_uboot(&tty, &image, load_addr, &after, p.console_baud, p.soft_reboot) {
        Ok(mut port) => {
            println!("+ transferred; starting at {load_addr}");
            // Tail the boot on the fd ymodem already holds: opening the
            // tty again (or shelling out to `cat`) races macOS reverting
            // termios when the last fd closes, and `timeout` does not
            // exist there at all.
            use std::io::Write;
            for _ in 0..12 {
                let chunk = read_for(&mut port, 1);
                print!("{chunk}");
                let _ = std::io::stdout().flush();
            }
        }
        Err(e) => {
            eprintln!("serial load failed: {e}");
            eprintln!("fallback: copy {bin} to the SD/eMMC FAT partition, then:");
            eprintln!("    fatload mmc 0:1 {load_addr} {}.bin", p.package);
            eprintln!("    go {load_addr}");
            exit(1);
        }
    }
}

/// Names of other processes holding the console, if any. Two readers on
/// one tty split the bytes between them at random, which looks like a
/// dead board rather than a busy port: `cu` devices carry no lock on
/// macOS, so nothing else catches this. Best-effort; a missing `lsof`
/// means no opinion.
fn port_holders(tty: &str) -> Vec<String> {
    let Ok(out) = Command::new("lsof").args(["-F", "c", "--", tty]).output() else {
        return Vec::new();
    };
    let me = std::process::id().to_string();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix('c').map(str::to_string))
        .filter(|c| c != &me)
        .collect()
}

/// Refuse to share the console. Interleaving with a terminal emulator
/// wastes far more time than it saves.
fn demand_exclusive_console(tty: &str) {
    let holders = port_holders(tty);
    if !holders.is_empty() {
        eprintln!("{tty} is already open by: {}", holders.join(", "));
        eprintln!("close it first; two readers on one tty split the board's output between them");
        exit(1);
    }
}

/// Put the image where the board boots it from on its own: Y-modem it
/// into RAM, then have U-Boot write it to the FAT volume its `bootcmd`
/// reads. Only the console is involved, so this needs no USB gadget, no
/// root, and no host filesystem leaving its own metadata on the board.
fn uboot_install(p: &Platform, release: bool, load_addr: &str, inst: &Install) {
    use std::io::Write;

    let elf = elf_path(p, release);
    let bin = format!("target/{}.bin", p.package);
    exec(&mut objcopy_cmd(&llvm_tool("llvm-objcopy"), [&elf, "-O", "binary", &bin]));
    let image = std::fs::read(&bin).expect("read image");
    println!(
        "image: {bin} ({} bytes) -> {} on {}",
        image.len(),
        inst.file,
        inst.volume
    );

    let Some(tty) = console_port() else {
        eprintln!("no serial console found; U-Boot is only reachable over it");
        exit(1);
    };
    demand_exclusive_console(&tty);
    println!("+ console {tty} @{}, interrupting U-Boot", p.console_baud);
    stty(&tty, p.console_baud);

    let write = format!("fatwrite {} {load_addr} {} {:x}", inst.volume, inst.file, image.len());
    let mut port =
        match ymodem_to_uboot(&tty, &image, load_addr, &[write], p.console_baud, p.soft_reboot) {
            Ok(port) => port,
            Err(e) => {
                eprintln!("serial load failed: {e}");
                exit(1);
            }
        };

    // fatwrite names the byte count it committed. Anything else, a full
    // volume or a partition that is not there, leaves the board booting
    // its previous image and must not be reported as an install.
    let reply = read_for(&mut port, 6);
    print!("{reply}");
    let _ = std::io::stdout().flush();
    if !reply.contains("bytes written") {
        eprintln!("\nfatwrite did not confirm the write; the board still holds its old image");
        exit(1);
    }

    // Prove it, by running the same `bootcmd` a cold start runs. Not
    // `boot` and not `reset`: this U-Boot is built without CMD_BOOTD,
    // and with no watchdog or sysreset driver its `reset` prints
    // "resetting ..." and returns to the prompt.
    println!("+ written; running bootcmd to boot it from storage");
    let _ = port.write_all(b"run bootcmd\n");
    let mut seen = String::new();
    for _ in 0..25 {
        let chunk = read_for(&mut port, 1);
        print!("{chunk}");
        let _ = std::io::stdout().flush();
        seen.push_str(&chunk);
        if seen.contains("thyra>") {
            println!("\n+ booted from {} on {}", inst.file, inst.volume);
            return;
        }
    }
    eprintln!("\nthe board never reached a ThyraOS prompt; the image is installed but not proven");
    exit(1);
}

/// The MAiX Amigo's "Sipeed USB to Dual Uart" bridge: two cu.usbserial
/// ports, `(first, second)` in name order. The K210 console is the
/// second; the first only matters as the ISP gate (see [`Run::Kflash`]).
/// `THYRA_MAIX_TTY` overrides the console half.
fn maix_ports() -> Option<(String, String)> {
    let mut c: Vec<String> = std::fs::read_dir("/dev")
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("cu.usbserial") || n.starts_with("ttyUSB"))
        .map(|n| format!("/dev/{n}"))
        .collect();
    c.sort();
    if c.len() < 2 {
        return None;
    }
    let console = std::env::var("THYRA_MAIX_TTY").unwrap_or_else(|_| c[1].clone());
    Some((c[0].clone(), console))
}

/// Build the raw image and push it into the K210's SRAM over kflash's
/// ISP. Returns the console port, ready for tailing: kflash resets the
/// chip into the loaded image before exiting.
fn kflash_load(p: &Platform, release: bool) -> Result<String, String> {
    let elf = elf_path(p, release);
    let bin = format!("target/{}.bin", p.package);
    exec(&mut objcopy_cmd(
        &llvm_tool("llvm-objcopy"),
        [&elf, "-O", "binary", &bin],
    ));
    let Some((gate, console)) = maix_ports() else {
        return Err("need both bridge ports (cu.usbserial*); is the Amigo plugged in?".into());
    };

    // Hold the first port open across the download: without an active
    // claim on that channel the bridge never asserts the boot pin and
    // every kflash board profile dies at "Greeting fail". Held through
    // pyserial, NOT a bare open(): pyserial also applies termios and
    // raises DTR/RTS, and a bare fd (tried) still greets nothing. The
    // holder must die again before the loaded image runs, or the
    // console stays silent, so it is scoped to each attempt. Even held
    // right, ISP entry only takes about every other try; hence the
    // retries.
    println!("+ holding {gate} open via pyserial (gates ISP entry), kflash on {console}");
    for attempt in 1..=4 {
        // Leave the console's modem lines deasserted before the dance:
        // they are the K210's reset/boot straps, and a residual state
        // from an earlier open produced an unbroken run of eight
        // "Greeting fail"s that this cleared on the next try.
        let _ = Command::new("python3")
            .args([
                "-c",
                &format!(
                    "import serial,time; p=serial.Serial('{console}',115200); \
                     p.dtr=False; p.rts=False; time.sleep(0.2); p.close()"
                ),
            ])
            .status();
        let mut gate_open = Command::new("python3")
            .args([
                "-c",
                &format!("import serial,time; serial.Serial('{gate}',115200); time.sleep(600)"),
            ])
            .spawn()
            .map_err(|e| format!("spawning the port holder: {e}"))?;
        std::thread::sleep(std::time::Duration::from_millis(500));

        let mut c = Command::new("python3");
        c.args(["-m", "kflash", "-p", &console, "-b", "115200", "-s", &bin]);
        println!("+ python3 -m kflash -p {console} -b 115200 -s {bin} (attempt {attempt})");
        let result = c.status();
        let _ = gate_open.kill();
        let _ = gate_open.wait();
        match result {
            Ok(s) if s.success() => return Ok(console),
            Ok(_) => continue, // "Greeting fail": ISP entry is flaky, go again
            Err(e) => return Err(format!("running kflash: {e} (pip install kflash)")),
        }
    }
    Err("no ISP greeting in 4 attempts".into())
}

/// Write the raw image into the FPGA board's SPI flash at `offset` and
/// let the FPGA reboot from it. Returns the console port, opened only
/// after the write: the iCELink's serial port reads nothing if it was
/// opened across the JTAG traffic (measured 2026-11-27).
///
/// openFPGALoader reaches the flash through a JTAG-to-SPI bridge
/// bitstream it loads first, so the running gateware is replaced during
/// the write; when the write is done it reconfigures the FPGA from
/// flash, the gateware at offset 0 comes up, and its core resets into
/// this image. `THYRA_ICESUGAR_TTY` overrides the console.
fn spiflash_load(p: &Platform, release: bool, offset: &str, usb: &str) -> Result<String, String> {
    let elf = elf_path(p, release);
    let bin = format!("target/{}.bin", p.package);
    exec(&mut objcopy_cmd(&llvm_tool("llvm-objcopy"), [&elf, "-O", "binary", &bin]));
    let (vid, pid) = usb.split_once(':').ok_or("usb must be vid:pid")?;
    let loader = std::env::var("HOME")
        .map(|h| format!("{h}/oss-cad-suite/bin/openFPGALoader"))
        .ok()
        .filter(|p| std::path::Path::new(p).exists())
        .unwrap_or_else(|| "openFPGALoader".into());
    let mut c = Command::new(&loader);
    c.args(["-c", "cmsisdap", "--vid", &format!("0x{vid}"), "--pid", &format!("0x{pid}")]);
    c.args(["-f", "-o", offset, "--file-type", "raw", &bin]);
    println!("+ {loader} -f -o {offset} {bin}");
    match c.status() {
        Ok(s) if s.success() => {}
        Ok(s) => return Err(format!("openFPGALoader exited with {s}")),
        Err(e) => return Err(format!("running {loader}: {e} (install the OSS CAD Suite)")),
    }
    if let Ok(t) = std::env::var("THYRA_ICESUGAR_TTY") {
        return Ok(t);
    }
    std::fs::read_dir("/dev")
        .map_err(|e| e.to_string())?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .find(|n| n.starts_with("cu.usbmodem") || n.starts_with("ttyACM"))
        .map(|n| format!("/dev/{n}"))
        .ok_or_else(|| "no iCELink serial port (cu.usbmodem*/ttyACM*)".into())
}

/// First plausible USB-serial console, honouring `THYRA_DUOS_TTY`.
fn console_port() -> Option<String> {
    if let Ok(t) = std::env::var("THYRA_DUOS_TTY") {
        return Some(t);
    }
    if cfg!(target_os = "macos") {
        let mut c: Vec<String> = std::fs::read_dir("/dev")
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("cu.usbserial"))
            .map(|n| format!("/dev/{n}"))
            .collect();
        c.sort();
        return c.into_iter().next();
    }
    for prefix in ["/dev/ttyUSB", "/dev/ttyACM"] {
        for n in 0..4 {
            let p = format!("{prefix}{n}");
            if std::path::Path::new(&p).exists() {
                return Some(p);
            }
        }
    }
    None
}

/// Drive U-Boot's `loady` with a Y-modem batch transfer.
///
/// Y-modem here is deliberately minimal: one file, 1 KiB data blocks,
/// CRC-16/XMODEM, and the trailing empty header that ends the batch.
/// Push `image` into the board's RAM at `load_addr` over U-Boot's
/// Y-modem receiver, then run `after` at the prompt. The caller decides
/// what "after" means: branch to the image, or write it to storage.
fn ymodem_to_uboot(
    tty: &str,
    image: &[u8],
    load_addr: &str,
    after: &[String],
    baud: u32,
    soft_reboot: bool,
) -> Result<std::fs::File, String> {
    use std::io::Write;

    let mut port = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(tty)
        .map_err(|e| format!("open {tty}: {e}"))?;
    // Configure WHILE holding the port open: macOS reverts termios when
    // the last fd closes, so an stty that ran before this open is gone
    // by now (cost half an hour of silent wedge to learn).
    stty(tty, baud);

    // A previous run may have left U-Boot mid-`loady`: eight CANs abort
    // any pending Y-modem receive before we talk (see the pico README).
    port.write_all(&[0x18; 8]).map_err(|e| e.to_string())?;
    std::thread::sleep(std::time::Duration::from_millis(400));

    // Reach a `=>` prompt from WHEREVER the board is: a running ThyraOS
    // (its reboot lands back in U-Boot), a Linux getty (root login,
    // reboot), or U-Boot itself. Then catch the autoboot countdown by
    // spamming CR, which stops it without leaving junk on the line.
    port.write_all(b"\r").map_err(|e| e.to_string())?;
    let seen = read_for(&mut port, 2);
    if is_uboot_prompt(&seen) {
        // Already where we want to be: touch nothing.
    } else if seen.contains("thyra>") {
        // A board that cannot reboot itself must not be TOLD to: on
        // the Duo S `reboot` parks the core, so sending it turns a
        // recoverable state into one only a power cycle fixes. Say
        // what is needed instead of bricking the session.
        if !soft_reboot {
            return Err("board runs ThyraOS and cannot reboot itself \
                        (no SBI SRST on this SoC); power-cycle it and re-run"
                .into());
        }
        println!("+ board runs ThyraOS; rebooting it into U-Boot");
        port.write_all(b"reboot\r").map_err(|e| e.to_string())?;
    } else if seen.contains("login:") {
        println!("+ board runs Linux; logging in to reboot into U-Boot");
        port.write_all(b"root\r").map_err(|e| e.to_string())?;
        std::thread::sleep(std::time::Duration::from_secs(1));
        drain(&mut port);
        port.write_all(b"reboot\r").map_err(|e| e.to_string())?;
    } else if seen.contains("root@")
        || seen.contains("# ")
        || seen.contains("$ ")
        || seen.trim_end().ends_with('#')
        || seen.trim_end().ends_with('$')
    {
        // Already at a Linux shell (someone logged in earlier). The
        // trailing-character test catches prompts with no space after
        // them, like the Duo S's `[root@milkv-duo]~#`, which the two
        // "X " patterns miss entirely. It is only safe because the
        // U-Boot check above has already run: this board's U-Boot
        // prompt also ends in '#'.
        println!("+ board runs Linux at a shell; rebooting into U-Boot");
        port.write_all(b"reboot\r").map_err(|e| e.to_string())?;
    }
    if !is_uboot_prompt(&seen) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut caught = String::new();
        loop {
            if std::time::Instant::now() > deadline {
                return Err("no U-Boot prompt within 60 s".into());
            }
            port.write_all(b"\r").map_err(|e| e.to_string())?;
            caught.push_str(&read_for(&mut port, 1));
            if is_uboot_prompt(&caught) {
                break;
            }
        }
    }

    // Ask U-Boot to receive.
    for _ in 0..20 {
        port.write_all(b"\n").map_err(|e| e.to_string())?;
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drain(&mut port);
    port.write_all(format!("loady {load_addr}\n").as_bytes())
        .map_err(|e| e.to_string())?;

    // The receiver announces readiness with 'C' (CRC mode).
    wait_for(&mut port, b'C', 15)?;

    let name = b"thyraos.bin";
    let mut header = vec![0u8; 128];
    header[..name.len()].copy_from_slice(name);
    let size = format!("{}", image.len());
    header[name.len() + 1..name.len() + 1 + size.len()].copy_from_slice(size.as_bytes());
    send_block(&mut port, 0, &header)?;
    expect_ack(&mut port)?;
    wait_for(&mut port, b'C', 10)?;

    for (i, chunk) in image.chunks(1024).enumerate() {
        let mut block = vec![0x1a; 1024]; // pad with SUB, per the spec
        block[..chunk.len()].copy_from_slice(chunk);
        send_block(&mut port, (i + 1) as u8, &block)?;
        expect_ack(&mut port)?;
    }

    // Terminating handshake, which differs by U-Boot vintage: 2015.04
    // NAKs the first EOT and needs a second; 2024.01 ACKs it and sends
    // 'C' for the next file, answering a second EOT with CAN and
    // cancelling the transfer. Send one; repeat only if no 'C' arrived.
    port.write_all(&[0x04]).map_err(|e| e.to_string())?; // EOT
    if wait_for(&mut port, b'C', 3).is_err() {
        port.write_all(&[0x04]).map_err(|e| e.to_string())?;
        let _ = expect_ack(&mut port);
        let _ = wait_for(&mut port, b'C', 5);
    }
    send_block(&mut port, 0, &[0u8; 128])?; // empty header ends the batch
    let _ = expect_ack(&mut port);

    std::thread::sleep(std::time::Duration::from_millis(300));
    for c in after {
        port.write_all(format!("{c}\n").as_bytes())
            .map_err(|e| e.to_string())?;
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
    Ok(port)
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

fn send_block(port: &mut std::fs::File, seq: u8, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut pkt = Vec::with_capacity(data.len() + 5);
    pkt.push(if data.len() == 1024 { 0x02 } else { 0x01 }); // STX / SOH
    pkt.push(seq);
    pkt.push(!seq);
    pkt.extend_from_slice(data);
    pkt.extend_from_slice(&crc16(data).to_be_bytes());
    port.write_all(&pkt).map_err(|e| e.to_string())
}

/// Read whatever arrives within `secs` (termios min 0/time 5 makes
/// each read return after half a second of silence).
/// Bootloader prompts we know: plain U-Boot, and the vendor-renamed
/// ones (the RTD1619B's U-Boot says `Realtek> `).
fn is_uboot_prompt(text: &str) -> bool {
    // Vendor U-Boots rename the prompt freely. The Duo S ends its in
    // '#', which is also a root shell's, so this must be consulted
    // BEFORE the Linux heuristics or the board gets rebooted out of
    // the very prompt the harness was looking for.
    ["=> ", "Realtek> ", "U-Boot> ", "boot> ", "cv181x_c906#"]
        .iter()
        .any(|p| text.contains(p))
}

fn read_for(port: &mut std::fs::File, secs: u64) -> String {
    use std::io::Read;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let mut text = String::new();
    let mut buf = [0u8; 1024];
    while std::time::Instant::now() < deadline {
        if let Ok(n) = port.read(&mut buf) {
            if n > 0 {
                text.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        }
    }
    text
}

fn drain(port: &mut std::fs::File) {
    use std::io::Read;
    let mut buf = [0u8; 256];
    let _ = port.read(&mut buf);
}

fn wait_for(port: &mut std::fs::File, want: u8, secs: u64) -> Result<(), String> {
    use std::io::Read;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let mut buf = [0u8; 1];
    while std::time::Instant::now() < deadline {
        if let Ok(1) = port.read(&mut buf) {
            if buf[0] == want {
                return Ok(());
            }
        }
    }
    Err(format!("timed out waiting for {want:#04x} from the bootloader"))
}

fn expect_ack(port: &mut std::fs::File) -> Result<(), String> {
    wait_for(port, 0x06, 10)
}

/// JLinkExe from PATH, or the usual extracted/installed locations.
fn jlink_path() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        for base in [
            format!("{home}/.local/jlink/opt/SEGGER"),
            "/opt/SEGGER".to_string(),
        ] {
            if let Ok(dir) = std::fs::read_dir(&base) {
                for e in dir.flatten() {
                    let c = e.path().join("JLinkExe");
                    if c.exists() {
                        return c;
                    }
                }
            }
        }
    }
    PathBuf::from("JLinkExe")
}

fn run_qemu(p: &Platform, qemu: &str, args: &[&str], raw: bool, release: bool) {
    let kernel = if raw {
        let bin = format!("target/{}.bin", p.package);
        exec(&mut objcopy_cmd(
            &llvm_tool("llvm-objcopy"),
            [&elf_path(p, release), "-O", "binary", &bin],
        ));
        bin
    } else {
        elf_path(p, release)
    };
    println!("+ {qemu} (ctrl-a x to quit)");
    let mut c = Command::new(qemu);
    c.args(args).args(["-nographic", "-kernel", &kernel]);
    exec(&mut c);
}

/// objcopy both kernels to raw images (M7 → bank 1, M4 → bank 2), pad,
/// combine, copy onto the ST-LINK drive, tail the console.
fn flash_disco(p: &Platform, release: bool) {
    let m4_pkg = "stm32h745-m4"; // built alongside the M7 image in build()
    let profile = if release { "release" } else { "debug" };
    let objcopy = llvm_tool("llvm-objcopy");
    exec(&mut objcopy_cmd(&objcopy, [
        &elf_path(p, release),
        "-O",
        "binary",
        "target/disco-m7.bin",
    ]));
    let m4_elf = format!("target/thumbv7em-none-eabi/{profile}/{m4_pkg}");
    exec(&mut objcopy_cmd(&objcopy, [
        &m4_elf,
        "-O",
        "binary",
        "target/disco-m4.bin",
    ]));

    // Preflight: an image whose .thyra_tasks section is empty will boot to
    // heartbeats and nothing else; catch the "example not linked" trap.
    // llvm-objdump ships with every rustup toolchain (llvm-readelf does not).
    let mut check = Command::new("sh");
    check.args([
        "-c",
        &format!(
            "size=$({} -h {} | grep thyra_tasks | awk '{{print $3}}'); \
             if [ x$size = x -o x$size = x00000000 ]; then echo 'WARNING: no tasks registered in M7 image!'; fi",
            llvm_tool("llvm-objdump").display(),
            elf_path(p, release)
        ),
    ]);
    exec(&mut check);

    let m7 = std::fs::read("target/disco-m7.bin").unwrap();
    let m4 = std::fs::read("target/disco-m4.bin").unwrap();
    assert!(m7.len() <= 0x100000, "M7 image exceeds flash bank 1");
    let mut image = m7;
    image.resize(0x100000, 0xff); // 0xFF = erased flash, programs as no-op
    image.extend_from_slice(&m4);
    std::fs::write("target/thyraos-disco.bin", &image).unwrap();
    println!("image: target/thyraos-disco.bin ({} bytes)", image.len());

    // Remount for a fresh view: after a previous flash the ST-LINK drive
    // re-enumerates, and copying into the stale mount silently goes
    // nowhere (the "phantom flash" failure mode). macOS automounts the
    // re-enumerated drive itself, so the dance is Linux-only.
    remount_disco();
    let Some(drive) = find_disco_drive() else {
        eprintln!("no DIS_H745* drive found; plug in the ST-LINK USB and re-run");
        exit(1);
    };
    println!("+ cp -> {}", drive.display());
    let dest = drive.join("thyraos-disco.bin");
    std::fs::copy("target/thyraos-disco.bin", &dest).unwrap();
    exec(&mut Command::new("sync"));
    // Confirm the programmer consumed the image (it deletes the file when
    // flashing starts); a file still present means the flash didn't happen.
    // The drive drops off the bus while programming; wait for it to come
    // back before looking.
    std::thread::sleep(std::time::Duration::from_secs(6));
    remount_disco();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !drive.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    if dest.exists() {
        eprintln!("warning: image not consumed by the programmer; flash may not have happened");
    } else {
        println!("+ image consumed: flash confirmed");
    }

    match disco_console_port(p) {
        Some(tty) => tail_console(&tty, 460800, 8, 10),
        None => println!("no console port found (set THYRA_DISCO_TTY); board is flashed"),
    }
}

fn remount_disco() {
    if cfg!(target_os = "macos") {
        return;
    }
    let mut remount = Command::new("sh");
    remount.args([
        "-c",
        "udisksctl unmount -b /dev/disk/by-label/DIS_H745XI >/dev/null 2>&1; \
         udisksctl mount -b /dev/disk/by-label/DIS_H745XI >/dev/null 2>&1; true",
    ]);
    exec(&mut remount);
}

/// The ST-LINK VCP: `/dev/ttyACM<n>` on Linux, `/dev/cu.usbmodem*` on
/// macOS. `THYRA_DISCO_TTY` overrides.
// ---- `cargo xtask test`: run the validation suite on one target ------------

/// Flash/boot the suite example and collect its verdict. Returns a
/// one-line outcome: "PASS 64/64", "FAIL ...", or "SKIP (reason)".
fn test_platform(p: &Platform, release: bool) -> String {
    let example = Some("suite".to_string());
    match &p.run {
        Run::Qemu { qemu, args, raw } => {
            build(p, release, &example, false);
            qemu_suite(p, qemu, args, *raw, release)
        }
        Run::DiscoFlash => {
            if find_disco_drive().is_none() {
                return "SKIP (no DIS_H745 drive; board not connected)".into();
            }
            build(p, release, &example, false);
            flash_disco(p, release);
            // The DISCO's onboard ST-LINK VCP drops bytes; merge runs.
            serial_suite(p, p.console_baud, 8, release)
        }
        Run::Probe { chip, jlink_device, load_addr, .. } => {
            build(p, release, &example, false);
            if !try_flash_probe(p, release, chip, jlink_device, load_addr) {
                return "SKIP (no flasher reached the board; connected?)".into();
            }
            // Boot-time background work must finish before timing tests
            // run: the XMC's cpuclk calibration busy-polls RTC edges at
            // priority 1 for up to ~10 s and distorts jitter numbers
            // (seen as suite fails 81/104 when triggered too early).
            std::thread::sleep(std::time::Duration::from_secs(12));
            // Merge rounds generously: even "clean" debug probes have
            // turned lossy after a replug (seen on the XMC's J-Link).
            serial_suite(p, p.console_baud, 8, release)
        }
        Run::UBoot { load_addr, .. } => {
            let Some(tty) = console_port() else {
                return "SKIP (no U-Boot serial console found)".into();
            };
            build(p, release, &example, false);
            let bin = format!("target/{}.bin", p.package);
            exec(&mut objcopy_cmd(
                &llvm_tool("llvm-objcopy"),
                [&elf_path(p, release), "-O", "binary", &bin],
            ));
            let image = match std::fs::read(&bin) {
                Ok(i) => i,
                Err(e) => return format!("SKIP (image unreadable: {e})"),
            };
            let flag = if cfg!(target_os = "macos") { "-f" } else { "-F" };
            let mut c = Command::new("stty");
            c.args([flag, &tty, &p.console_baud.to_string(), "raw", "-echo", "min", "0", "time", "5"]);
            let _ = c.status();
            let mut after: Vec<String> = if p.target.starts_with("armv7a") {
                vec!["dcache flush".into(), "icache off".into()]
            } else {
                Vec::new()
            };
            after.push(format!("go {load_addr}"));
            if let Err(e) = ymodem_to_uboot(&tty, &image, load_addr, &after, p.console_baud, p.soft_reboot) {
                return format!("SKIP (U-Boot load failed: {e})");
            }
            std::thread::sleep(std::time::Duration::from_secs(4));
            serial_suite(p, p.console_baud, 3, release)
        }
        Run::Kflash => {
            if maix_ports().is_none() {
                return "SKIP (Amigo bridge ports not present)".into();
            }
            build(p, release, &example, false);
            if let Err(e) = kflash_load(p, release) {
                return format!("SKIP (kflash load failed: {e})");
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
            serial_suite(p, p.console_baud, 3, release)
        }
        Run::SpiFlash { offset, usb } => {
            build(p, release, &example, false);
            if let Err(e) = spiflash_load(p, release, offset, usb) {
                return format!("SKIP (SPI flash write failed: {e})");
            }
            serial_suite(p, p.console_baud, 3, release)
        }
    }
}

fn qemu_suite(p: &Platform, qemu: &str, args: &[&str], raw: bool, release: bool) -> String {
    use std::io::Read;
    let kernel = if raw {
        let bin = format!("target/{}.bin", p.package);
        exec(&mut objcopy_cmd(
            &llvm_tool("llvm-objcopy"),
            [&elf_path(p, release), "-O", "binary", &bin],
        ));
        bin
    } else {
        elf_path(p, release)
    };
    let mut c = Command::new(qemu);
    c.args(args)
        .args(["-nographic", "-kernel", &kernel])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let Ok(mut child) = c.spawn() else {
        return format!("SKIP ({qemu} not runnable)");
    };
    let mut out = child.stdout.take().unwrap();
    let mut text = String::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let mut buf = [0u8; 4096];
    while std::time::Instant::now() < deadline {
        match out.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                text.push_str(&String::from_utf8_lossy(&buf[..n]));
                if thyra_suite_report::finished(&text) {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let verdict = parse_suite(&text).unwrap_or_else(|| "FAIL (no suite verdict before timeout)".into());
    record_bench(p, &text, &verdict, release);
    verdict
}

/// Drive `suite` over a serial console, merging several runs because
/// some debug probes (the DISCO's ST-LINK V3E) drop bytes.
fn serial_suite(p: &Platform, baud: u32, rounds: u32, release: bool) -> String {
    use std::io::{Read, Write};
    let Some(tty) = probe_console(p, baud) else {
        return "SKIP (no answering console found)".into();
    };
    println!("+ console {tty} @ {baud}");
    let Ok(mut port) = std::fs::OpenOptions::new().read(true).write(true).open(&tty) else {
        return "SKIP (console busy)".into();
    };
    stty(&tty, baud);
    let mut merged = String::new();

    // The image runs the suite at boot. Asking for another one on top
    // of a run that is still going collides with it: the helper Task
    // slots are still spawned, so every case fails AlreadySpawned and
    // the whole round is wasted. Found on the Duo S, which is slow
    // enough for the boot run to still be in its soak when the
    // harness attaches; the faster boards happened to be finished.
    //
    // So listen first, and take the boot run's verdict if it lands:
    // it is a real run of the same suite, and using it saves a round.
    {
        let mut boot = String::new();
        let mut buf = [0u8; 4096];
        let hard = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let mut last = std::time::Instant::now();
        while std::time::Instant::now() < hard {
            match port.read(&mut buf) {
                Ok(n) if n > 0 => {
                    boot.push_str(&String::from_utf8_lossy(&buf[..n]));
                    last = std::time::Instant::now();
                    if thyra_suite_report::finished(&boot)
                    {
                        break;
                    }
                }
                // Quiet for three seconds: either the boot run has
                // finished and we are at a prompt, or we attached
                // after it was over. Either way, stop waiting.
                _ => {
                    if last.elapsed() > std::time::Duration::from_secs(3) {
                        break;
                    }
                }
            }
        }
        if !boot.trim().is_empty() {
            println!("+ boot-time run: {} bytes before asking for one", boot.len());
        }
        merged.push_str(&boot);
        if let Some(v) = parse_suite(&merged) {
            record_bench(p, &merged, &v, release);
            // A pass is not the whole story: the board should still
            // have a usable shell once its boot run is done. Ask, and
            // say so either way. The Duo S passes and then stops
            // answering, which a verdict line alone cannot show.
            let _ = port.write_all(b"\r");
            let after = read_for(&mut port, 3);
            if after.contains("thyra>") {
                println!("+ shell answers after the run");
            } else {
                let sample: String = after
                    .chars()
                    .take(120)
                    .map(|c| if c.is_ascii_graphic() || c == ' ' { c } else { '.' })
                    .collect();
                println!(
                    "+ NO shell answer after the run ({} bytes: {sample})",
                    after.len()
                );
            }
            return v;
        }
    }

    for round in 0..rounds {
        let _ = port.write_all(b"suite\r");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(75);
        let mut text = String::new();
        let mut buf = [0u8; 4096];
        while std::time::Instant::now() < deadline {
            if let Ok(n) = port.read(&mut buf) {
                if n > 0 {
                    text.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if thyra_suite_report::finished(&text) {
                        break;
                    }
                }
            }
        }
        merged.push_str(&text);
        if let Some(v) = parse_suite(&merged) {
            record_bench(p, &merged, &v, release);
            return v;
        }
        println!("+ round {} inconclusive (lossy console), retrying", round + 1);
    }
    // Show what DID arrive. "No verdict" has two very different
    // causes: a lossy console that mangled a real run, and a board
    // that printed nothing because the image never came up. Silence
    // and garbage look identical in the summary line, so print the
    // tail and let the reader tell them apart.
    let tail: String = merged
        .chars()
        .rev()
        .take(400)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|c| if c.is_ascii_graphic() || c == ' ' || c == '\n' { c } else { '.' })
        .collect();
    if merged.trim().is_empty() {
        println!("+ console said NOTHING across {rounds} rounds");
    } else {
        println!("+ last {} bytes received:\n{tail}", tail.len());
    }
    "FAIL (no clean suite verdict; console too lossy?)".into()
}

fn stty(tty: &str, baud: u32) {
    let flag = if cfg!(target_os = "macos") { "-f" } else { "-F" };
    let mut c = Command::new("stty");
    c.args([flag, tty, &baud.to_string(), "raw", "-echo", "min", "0", "time", "5"]);
    let _ = c.status();
}

/// Find the tty where a ThyraOS shell answers a newline with its prompt;
/// a board with a known probe is only looked for on that probe's port.
/// Whether this board's tree asks for a romdisk.
///
/// Read from the board's own `board.dts` rather than a list here: the
/// tree is where a board says what it has, and a list in the build tool
/// would be a second place to keep in step.
fn board_wants_romdisk(p: &Platform) -> bool {
    std::fs::read_to_string(format!("bsp/{}/board.dts", p.board))
        .map(|t| t.contains("thyra,romdisk"))
        .unwrap_or(false)
}

/// The romdisk's block size, in bytes.
///
/// Small, because the whole image is linked into the board's flash and
/// littlefs rounds everything up to a block. The device is read-only,
/// so the usual reason for a large block (matching a NOR's erase size)
/// does not apply.
const ROMDISK_BLOCK: u32 = 512;

/// A RAM-backed flash with NOR semantics, for building an image the
/// board will only ever read.
struct RamFlash {
    data: Vec<u8>,
}

impl thyra_hal::Flash for RamFlash {
    fn block_size(&self) -> u32 {
        ROMDISK_BLOCK
    }
    fn block_count(&self) -> u32 {
        self.data.len() as u32 / ROMDISK_BLOCK
    }
    fn read(&mut self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), thyra_hal::BusError> {
        let s = (block * ROMDISK_BLOCK + off) as usize;
        buf.copy_from_slice(&self.data[s..s + buf.len()]);
        Ok(())
    }
    fn program(&mut self, block: u32, off: u32, src: &[u8]) -> Result<(), thyra_hal::BusError> {
        let s = (block * ROMDISK_BLOCK + off) as usize;
        // NOR: programming clears bits, it never sets them.
        for (d, &b) in self.data[s..s + src.len()].iter_mut().zip(src) {
            *d &= b;
        }
        Ok(())
    }
    fn erase(&mut self, block: u32) -> Result<(), thyra_hal::BusError> {
        let s = (block * ROMDISK_BLOCK) as usize;
        self.data[s..s + ROMDISK_BLOCK as usize].fill(0xFF);
        Ok(())
    }
}

/// Build a littlefs image holding every program, for a board with no
/// storage of its own to put them on.
///
/// The same filesystem the board mounts anywhere else, so there is one
/// on-disk format in the system and not a second read-only one. Sized
/// by trying: littlefs's own overhead depends on what is written, so
/// the image grows until the writes fit rather than being calculated.
fn build_romdisk(dir: &std::path::Path) -> Vec<u8> {
    let files: Vec<(String, Vec<u8>)> = ROM_APPS
        .iter()
        .map(|(_, stem)| {
            let bytes = std::fs::read(dir.join(stem)).expect("read staged program");
            ((*stem).to_string(), bytes)
        })
        .collect();
    let payload: usize = files.iter().map(|(_, b)| b.len()).sum();
    let mut blocks = (payload as u32 / ROMDISK_BLOCK) + 8;
    loop {
        let flash = RamFlash { data: vec![0xFF; (blocks * ROMDISK_BLOCK) as usize] };
        // Leaked on purpose: this process builds one image and exits,
        // and the filesystem wants buffers that outlive the volume.
        let bufs: &'static thyra_lfs::Buffers = Box::leak(Box::new(thyra_lfs::Buffers::new()));
        match thyra_lfs::mkfs::mkfs(flash, bufs).and_then(|mut v| {
            // Into `/bin`, where a bare word is looked for. A program
            // at the volume's root would be visible in `ls /` and not
            // runnable by name, which is the worst of both.
            v.mkdir("bin")?;
            for (name, bytes) in &files {
                let mut path = String::from("bin/");
                path.push_str(name);
                v.write_all(&path, bytes)?;
            }
            Ok(v)
        }) {
            Ok(v) => {
                let img = v.into_device().data;
                println!("+ romdisk ({} bytes, {} programs)", img.len(), files.len());
                return img;
            }
            Err(_) if blocks < 4096 => blocks += 8,
            Err(e) => {
                eprintln!("romdisk: will not fit ({e:?})");
                exit(1);
            }
        }
    }
}

/// Send every program to the board's `/bin`, over its console.
///
/// The board does the receiving with its `recv` command; this drives
/// it. Nothing is embedded in the image, so a board gets its programs
/// the way it gets anything else it did not boot with: from here.
fn push_apps(p: &Platform, release: bool) {
    let dir = build_tapps(p, release);
    let Some(tty) = probe_console(p, p.console_baud) else {
        eprintln!("apps: no answering console found");
        exit(1);
    };
    println!("+ console {tty} @ {}", p.console_baud);
    let mut port = match std::fs::OpenOptions::new().read(true).write(true).open(&tty) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("apps: cannot open {tty} ({e})");
            exit(1);
        }
    };
    stty(&tty, p.console_baud);
    // `/bin` may not be there on a board that has never had programs.
    // Already-exists is the ordinary answer and not worth reporting.
    send_line(&mut port, "mkdir /bin");
    let _ = read_for(&mut port, 1);

    let mut failed = 0;
    for (_, stem) in ROM_APPS {
        let local = dir.join(stem);
        let bytes = std::fs::read(&local).expect("read staged program");
        match push_file(&mut port, &bytes, &format!("/bin/{stem}")) {
            Ok(()) => println!("+ /bin/{stem} ({} bytes)", bytes.len()),
            Err(e) => {
                eprintln!("apps: /bin/{stem}: {e}");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        exit(1);
    }
}

/// One file, over the console, to `remote`.
///
/// The board acknowledges every chunk, so the transfer runs at the
/// speed its flash manages rather than the speed of the wire, and
/// nothing is buffered that could be dropped. It reports the length and
/// an FNV-1a of what it wrote; this checks both, and that is the same
/// number the board's own `fsum` prints, so a doubtful file can be
/// checked again later by hand.
fn push_file(port: &mut std::fs::File, data: &[u8], remote: &str) -> Result<(), String> {
    use std::io::Write;
    // Must match the board's RECV_CHUNK: it acknowledges in these.
    const CHUNK: usize = 256;
    send_line(port, &format!("recv {remote}"));
    expect(port, "RECV READY", 10)?;
    write!(port, "{}\n", data.len()).map_err(|e| e.to_string())?;
    port.flush().ok();
    // Opening the file touches the flash; the board says when it is
    // ready for bytes rather than merely for a size.
    expect(port, "RECV OPEN", 20)?;
    let mut sent = 0;
    while sent < data.len() {
        let n = CHUNK.min(data.len() - sent);
        port.write_all(&data[sent..sent + n]).map_err(|e| e.to_string())?;
        port.flush().ok();
        sent += n;
        expect(port, &format!("RECV ACK {sent}"), 30)?;
    }
    let mut hash: u32 = 0x811C_9DC5;
    for &b in data {
        hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
    }
    // Wait for the whole line, not just its first word: the board's
    // length and checksum arrive after it, and matching on `RECV DONE`
    // alone succeeds before they have been read.
    let want = format!("RECV DONE {} {hash:#010x}", data.len());
    expect(port, &want, 30).map(|_| ()).map_err(|e| format!("{e} (board did not confirm the bytes it wrote)"))
}

fn send_line(port: &mut std::fs::File, line: &str) {
    use std::io::Write;
    // A character at a time: the board's line editor is a shell, and
    // pacing costs nothing next to a flash write.
    for b in line.bytes() {
        let _ = port.write_all(&[b]);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let _ = port.write_all(b"\r");
    let _ = port.flush();
}

/// Read until `token` appears, or give up. Returns everything read.
fn expect(port: &mut std::fs::File, token: &str, secs: u64) -> Result<String, String> {
    use std::io::Read;
    let mut got = String::new();
    let mut buf = [0u8; 1024];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        match port.read(&mut buf) {
            Ok(n) if n > 0 => {
                got.push_str(&String::from_utf8_lossy(&buf[..n]));
                if got.contains(token) {
                    return Ok(got);
                }
            }
            _ => std::thread::sleep(std::time::Duration::from_millis(2)),
        }
    }
    let tail: String = got.chars().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect();
    Err(format!("timed out waiting for `{token}` (last saw: {tail:?})"))
}

fn probe_console(p: &Platform, baud: u32) -> Option<String> {
    use std::io::{Read, Write};
    let mut candidates: Vec<String> = if cfg!(target_os = "macos") {
        std::fs::read_dir("/dev")
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("cu.usbmodem") || n.starts_with("cu.usbserial"))
            .map(|n| format!("/dev/{n}"))
            .collect()
    } else {
        serial_ttys()
    };
    prefer_probe_tty(p, &mut candidates);
    for tty in candidates {
        let Ok(mut port) = std::fs::OpenOptions::new().read(true).write(true).open(&tty) else {
            continue;
        };
        stty(&tty, baud);
        let _ = port.write_all(b"\r");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut text = String::new();
        let mut buf = [0u8; 512];
        while std::time::Instant::now() < deadline {
            if let Ok(n) = port.read(&mut buf) {
                if n > 0 {
                    text.push_str(&String::from_utf8_lossy(&buf[..n]));
                    // A prompt, or the suite already talking: a board
                    // whose boot run is in progress (the LPC's takes
                    // minutes) answers a newline with test lines, not
                    // a prompt, and is just as much a console.
                    if text.contains("thyra>") || text.contains("TEST ") || text.contains("SUITE ") {
                        return Some(tty);
                    }
                }
            }
        }
    }
    None
}

/// The verdict a transcript carries, in the grammar's own words (see
/// the `thyra-suite-report` crate, which the suite prints through).
fn parse_suite(text: &str) -> Option<String> {
    thyra_suite_report::parse(text).map(|o| o.to_string())
}

/// Where a board's last measured figures are kept.
const BENCH_DIR: &str = "docs/bench";

/// The cargo profile a run measured, as a record spells it.
fn profile_name(release: bool) -> &'static str {
    if release {
        "release"
    } else {
        "debug"
    }
}

/// One short command, run for its output, empty when it fails.
fn out_of(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Keep this run's measurements, one file per board.
///
/// Tracked rather than left in `target/`, because a report is supposed
/// to cover every board the project supports and they are never all on
/// the bench at once. A figure from a board measured in July is still
/// the truth about that board until someone measures it again, and the
/// record says when it was taken and against which commit.
///
/// A run whose numbers did not survive the console leaves the previous
/// record alone. A lossy transcript is not evidence that a board got
/// slower, and half a record is worse than an old one.
fn record_bench(p: &Platform, text: &str, verdict: &str, release: bool) {
    let found: Vec<_> = thyra_suite_report::measurements(text).collect();
    if found.is_empty() {
        return;
    }
    let mut out = String::new();
    out.push_str("# The suite's own measurements, written by `cargo xtask test`.\n");
    out.push_str("# Not hand-edited: `cargo xtask report` reads these.\n");
    out.push_str(&format!("board {}\n", p.board));
    out.push_str(&format!("arch {}\n", p.arch));
    // An emulator measures the host it runs on. Marking it here keeps
    // the report from putting a QEMU figure beside a silicon one as
    // though they answered the same question.
    out.push_str(&format!(
        "kind {}\n",
        if matches!(p.run, Run::Qemu { .. }) { "emulated" } else { "silicon" }
    ));
    // Which build was measured. A debug image is several times slower
    // than a release one on the same part, so a table that mixed them
    // silently would read as a hardware difference.
    out.push_str(&format!("profile {}\n", profile_name(release)));
    out.push_str(&format!("date {}\n", out_of("date", &["+%Y-%m-%d"])));
    out.push_str(&format!("commit {}\n", out_of("git", &["rev-parse", "--short", "HEAD"])));
    out.push_str(&format!("suite {verdict}\n"));
    for m in &found {
        out.push_str(&format!("{m}\n"));
    }
    let _ = std::fs::create_dir_all(BENCH_DIR);
    // One record per board and profile, so measuring a release build
    // adds a column instead of overwriting the debug figures.
    let path = format!("{BENCH_DIR}/{}-{}.txt", p.board, profile_name(release));
    match std::fs::write(&path, out) {
        Ok(()) => println!("+ {path} ({} measurements)", found.len()),
        Err(e) => eprintln!("! could not write {path}: {e}"),
    }
}


fn disco_console_port(p: &Platform) -> Option<String> {
    if let Ok(t) = std::env::var("THYRA_DISCO_TTY") {
        return Some(t);
    }
    if cfg!(target_os = "macos") {
        let mut candidates: Vec<String> = std::fs::read_dir("/dev")
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("cu.usbmodem"))
            .map(|n| format!("/dev/{n}"))
            .collect();
        candidates.sort();
        prefer_probe_tty(p, &mut candidates);
        return candidates.into_iter().next();
    }
    let mut candidates = serial_ttys();
    prefer_probe_tty(p, &mut candidates);
    candidates.into_iter().next()
}

/// Wait `wait` seconds (a DISCO reflash needs several), then mirror
/// the console for `secs` seconds. The port stays open across the stty
/// call: macOS reverts termios settings on last close, so a separate
/// stty-then-cat loses the baud.
fn tail_console(tty: &str, baud: u32, wait: u64, secs: u64) {
    use std::io::{Read, Write};
    println!("+ tailing {tty} @ {baud} ({secs} s)");
    std::thread::sleep(std::time::Duration::from_secs(wait));
    let Ok(mut port) = std::fs::OpenOptions::new().read(true).write(true).open(tty) else {
        eprintln!("cannot open {tty}; board is flashed regardless");
        return;
    };
    let flag = if cfg!(target_os = "macos") { "-f" } else { "-F" };
    let mut stty = Command::new("stty");
    // min 0 / time 5: reads return empty after 0.5 s instead of blocking
    // forever on a silent board, so the deadline below always fires.
    stty.args([flag, tty, &baud.to_string(), "raw", "-echo", "min", "0", "time", "5"]);
    exec(&mut stty);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let mut out = std::io::stdout();
    let mut buf = [0u8; 256];
    while std::time::Instant::now() < deadline {
        if let Ok(n) = port.read(&mut buf) {
            if n > 0 {
                let _ = out.write_all(&buf[..n]);
                let _ = out.flush();
            }
        }
    }
    println!();
}

fn objcopy_cmd(tool: &std::path::Path, args: [&str; 4]) -> Command {
    let mut c = Command::new(tool);
    c.args(args);
    c
}

fn find_disco_drive() -> Option<PathBuf> {
    let mut roots = vec![PathBuf::from("/Volumes")];
    if let Ok(user) = std::env::var("USER") {
        roots.push(PathBuf::from("/media").join(&user));
        roots.push(PathBuf::from("/run/media").join(&user));
    }
    for root in roots {
        let Ok(dir) = std::fs::read_dir(root) else { continue };
        for entry in dir.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .map(|n| n.to_string_lossy().starts_with("DIS_H745"))
                .unwrap_or(false)
            {
                return Some(path);
            }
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
    let vv = String::from_utf8(
        Command::new("rustc").args(["-vV"]).output().expect("rustc -vV").stdout,
    )
    .unwrap();
    let host = vv
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .expect("host triple in rustc -vV")
        .to_string();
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

/// What one board's record holds.
struct Record {
    board: String,
    arch: String,
    /// "silicon" or "emulated": whether these figures came off a part.
    kind: String,
    /// "debug" or "release": which build was measured.
    profile: String,
    date: String,
    commit: String,
    suite: String,
    /// `(metric, unit) -> value`, so a figure in cycles never lands in
    /// the nanosecond table.
    values: std::collections::BTreeMap<(String, String), u64>,
}

fn read_records() -> Vec<Record> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir(BENCH_DIR) else {
        return out;
    };
    for e in dir.flatten() {
        let path = e.path();
        if path.extension().and_then(|s| s.to_str()) != Some("txt") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let field = |k: &str| -> String {
            text.lines()
                .find_map(|l| l.strip_prefix(&format!("{k} ")))
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let mut values = std::collections::BTreeMap::new();
        for m in thyra_suite_report::measurements(&text) {
            values.insert((m.name.to_string(), m.unit.as_str().to_string()), m.value);
        }
        out.push(Record {
            board: field("board"),
            arch: field("arch"),
            kind: field("kind"),
            profile: field("profile"),
            date: field("date"),
            commit: field("commit"),
            suite: field("suite"),
            values,
        });
    }
    // Silicon first, then emulators: the figures that mean something
    // about this OS come before the ones that mean something about a
    // laptop.
    out.sort_by(|a, b| {
        (a.kind != "silicon", &a.board, a.profile != "release")
            .cmp(&(b.kind != "silicon", &b.board, b.profile != "release"))
    });
    out
}

/// A figure with thousands separators, because six digits of
/// nanoseconds is unreadable in a table and these are read by eye.
fn grouped(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Write `docs/benchmarks.md` from every record on disk.
fn write_report() {
    let records = read_records();
    if records.is_empty() {
        eprintln!("no records under {BENCH_DIR} yet: run `cargo xtask test <board>` first");
        exit(1);
    }
    // Every metric any board reported, in a fixed order so the table
    // does not reshuffle between runs.
    let mut metrics: Vec<(String, String)> = records
        .iter()
        .flat_map(|r| r.values.keys().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    metrics.sort();

    let mut md = String::new();
    md.push_str("# Benchmarks\n\n");
    md.push_str(
        "What each board actually does, measured by the validation suite and written\n\
         here by `cargo xtask report`. Nothing in this file is hand-edited.\n\n\
         These are measurements, not the bounds the suite tests against. A bound is set\n\
         at roughly three times the worst figure ever observed on that part, so it can\n\
         only catch a collapse; these numbers are what catch a regression. The suite\n\
         prints both, and `docs/testing.md` explains the tests themselves.\n\n\
         A board appears once it has been measured, and its row keeps the date and the\n\
         commit it was measured at. Boards are not all on the bench at once, so a figure\n\
         may predate the one beside it; the columns say when.\n\n\
         **An emulated column measures the host, not a part.** QEMU is in the tables\n\
         because the suite runs there and a regression shows up there first, but its\n\
         jitter and tick figures are a laptop's scheduler and its cycle counts are not a\n\
         part's. Marked with an asterisk, and never to be compared against silicon.\n\n",
    );

    md.push_str("| board | arch | kind | profile | suite | measured | commit |\n| --- | --- | --- | --- | --- | --- | --- |\n");
    for r in &records {
        md.push_str(&format!(
            "| `{}` | {} | {} | {} | {} | {} | `{}` |\n",
            r.board, r.arch, r.kind, r.profile, r.suite, r.date, r.commit
        ));
    }
    md.push('\n');

    for unit in ["ns", "cyc", "permille", "count"] {
        let rows: Vec<&(String, String)> = metrics.iter().filter(|(_, u)| u == unit).collect();
        if rows.is_empty() {
            continue;
        }
        md.push_str(match unit {
            "ns" => "## Time, in nanoseconds\n\nThe comparable figures: what a part takes in wall time, whatever it is clocked at.\n\n",
            "cyc" => "## The same, in core cycles\n\nWhat the part spent rather than how fast it is clocked. A cycle count that moves\nwhile the nanoseconds hold still is a clock change; the reverse is a code change.\n\n",
            "permille" => "## Deviation, in parts per thousand\n\n",
            _ => "## Counts\n\n",
        });
        md.push_str("| metric |");
        for r in &records {
            let mark = if r.kind == "silicon" { "" } else { "*" };
            let profile = if r.profile == "release" { " rel" } else { " dbg" };
            md.push_str(&format!(" {}{profile}{mark} |", r.arch));
        }
        md.push_str("\n| --- |");
        for _ in &records {
            md.push_str(" ---: |");
        }
        md.push('\n');
        for key in rows {
            md.push_str(&format!("| `{}` |", key.0));
            for r in &records {
                match r.values.get(key) {
                    Some(v) => md.push_str(&format!(" {} |", grouped(*v))),
                    None => md.push_str(" - |"),
                }
            }
            md.push('\n');
        }
        if records.iter().any(|r| r.kind != "silicon") {
            md.push_str("\n\\* emulated: the host's figures, not a part's.\n");
        }
        md.push('\n');
    }

    match std::fs::write("docs/benchmarks.md", &md) {
        Ok(()) => println!(
            "+ docs/benchmarks.md ({} boards, {} metrics)",
            records.len(),
            metrics.len()
        ),
        Err(e) => {
            eprintln!("! could not write docs/benchmarks.md: {e}");
            exit(1);
        }
    }
}
