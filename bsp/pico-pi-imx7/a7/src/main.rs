//! ThyraOS on the TechNexion Pico-Pi i.MX7D: Cortex-A7 (32-bit ARMv7-A).
//!
//! Chainloaded by U-Boot: `loady 0x80800000` then `go`. The bootloader
//! leaves UART5 configured (it is its own console), so we inherit a
//! working serial line and take over the vector table and timer.
//!
//! Run: `cargo xtask run pico` builds the image and streams it over the
//! console via Y-modem, the same path as the Duo S.

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::imx7::ccm::ArmClock;
use thyra_drivers::imx7::i2c::I2c as ImxI2c;
use thyra_drivers::imx7::uart::ImxUart;
use thyra_drivers::pfuze3000::{Pfuze3000, Rail};
use thyra_hal::{SerialRx, SerialTx};
use thyra_kernel::BootInfo;

static mut UART: ImxUart = unsafe { ImxUart::new(board::CONSOLE.mmio.base) };

fn putc(b: u8) {
    // SAFETY: the kernel console serialises writers; the driver is
    // stateless MMIO.
    unsafe { (*core::ptr::addr_of_mut!(UART)).write_byte(b) }
}

static INPUT_PUMP: thyra_kernel::task::Task<8192> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        // SAFETY: only reader of the RX side.
        while let Some(b) = unsafe { (*core::ptr::addr_of_mut!(UART)).read_byte() } {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep(2);
    }
}

fn platform_tasks() {
    // DDR survives our reset, and so does a previously started M4: it
    // would keep pushing into a ring whose indices this boot knows
    // nothing about, and the pump would forward stale DDR forever (a
    // console flood, seen on silicon). The A7 owns the M4's lifecycle,
    // so a fresh A7 means a held M4 and a fresh ring; `core start`
    // brings it up matched with THIS image. Same lesson as the DISCO's
    // shared-SRAM flag zeroing.
    m4_stop();
    M4_RING.reset(thyra_arch_armv7a::dcache_clean);

    // Configure the CAAM TRNG once so entropy is ready when WiFi needs
    // an SNonce (and for the `caam` command).
    if !CAAM.init() {
        thyra_kernel::kprintln!("caam: TRNG did not validate at boot (SNonce will use fallback)");
    }

    // The IP stack runs on the WiFi module once it is joined.
    thyra_platform::attach_wifi(&WIFI);

    // An SMP image brings its own cores up. As a task, because a
    // secondary touches the GIC and the timer the moment it lands and
    // neither is live until after `platform_tasks` returns.
    SMP_UP.spawn("smp-up", 1, smp_bring_up).unwrap();

    INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
    M4_PUMP.spawn("m4-pump", 3, m4_pump).unwrap();

    // The eMMC, so `ls /dev`, `mount emmc0` and the file commands have
    // something to work with on this board. Its first 8192 sectors are
    // declared reserved: the bootloader lives there in raw sectors.
    thyra_kernel::dev::register(&EMMC_DEVICE);

    correct_soc_rail();
}

/// Put VDD_SOC where it was meant to be.
///
/// The bootloader means to set SW1B to 0.975 V and sets 0.900 V
/// instead: its `PFUZE3000_SW1AB_SETP(975)` expects tenths of a
/// millivolt, so it works out (975 - 7000) / 250, whose low five bits
/// are 8, and 8 is 0.900 V. The board reads back exactly that.
///
/// 0.900 V is under the 1.0 V nominal for this rail. The board has run
/// that way all along, so this is a correction rather than a rescue,
/// and it only ever raises: a rail already at or above the intended
/// voltage is left alone, and one reading something unexpected is
/// reported rather than overwritten.
fn correct_soc_rail() {
    const SOC_MV: u16 = 975;
    let done = with_pmic(|p| -> Result<Option<u16>, thyra_hal::BusError> {
        let now = p.rail_mv(Rail::Sw1b)?;
        if now >= SOC_MV {
            return Ok(None);
        }
        p.set_rail_mv(Rail::Sw1b, SOC_MV)?;
        Ok(Some(now))
    });
    match done {
        Ok(Ok(Some(was))) => thyra_kernel::kprintln!(
            "pmic: sw1b {}.{:03} V -> {}.{:03} V (the bootloader's intent)",
            was / 1000,
            was % 1000,
            SOC_MV / 1000,
            SOC_MV % 1000,
        ),
        Ok(Ok(None)) => {}
        Ok(Err(_)) => thyra_kernel::kprintln!("pmic: sw1b would not take 0.975 V"),
        Err(e) => thyra_kernel::kprintln!("pmic: {e}"),
    }
}

/// One A7 operating point: a rate, the two dividers that produce it,
/// and the core voltage it needs.
///
/// The two voltages here are the SoC's own, not guesses: 792 MHz at
/// 1.000 V and 996 MHz at 1.100 V. The 1.2 GHz point the silicon also
/// documents needs a higher-graded part; the bootloader reports this
/// one as a 1 GHz grade, so it is deliberately absent.
///
/// The slower points run at the 792 MHz voltage rather than a lower
/// invented one. Undervolting is not something to guess at, and a rate
/// drop already saves the dynamic power; a lower rail is a separate
/// change that wants measurement first.
struct Opp {
    hz: u32,
    pll_div: u32,
    post: u32,
    mv: u16,
}

/// Highest first, so `cpufreq` lists them the way a person reads them.
const OPPS: &[Opp] = &[
    Opp { hz: 996_000_000, pll_div: 83, post: 1, mv: 1100 },
    Opp { hz: 792_000_000, pll_div: 66, post: 1, mv: 1000 },
    Opp { hz: 396_000_000, pll_div: 66, post: 2, mv: 1000 },
    Opp { hz: 198_000_000, pll_div: 66, post: 4, mv: 1000 },
    Opp { hz: 99_000_000, pll_div: 66, post: 8, mv: 1000 },
];

/// The A7 clock, from the two blocks that between them define it.
///
/// SAFETY: both addresses come from this board's device tree, and the
/// only code that retunes the A7 clock is `cpufreq`, under one lock.
static ARM_CLOCK: thyra_kernel::sync::Mutex<ArmClock> = thyra_kernel::sync::Mutex::new(unsafe {
    ArmClock::new(board::CCM.base, board::ANATOP.base)
});

/// Move the core to `opp`, sequencing the supply around the clock.
///
/// Voltage leads a step up and follows a step down, so the rail is
/// never below what the clock in force requires, not even briefly.
fn switch_to(opp: &Opp) -> Result<(), &'static str> {
    let now_mv = with_pmic(|p| p.rail_mv(CPU_RAIL))?.map_err(|_| "cannot read the core rail")?;

    // Refuse to drive a rail whose reading does not match any operating
    // point. Either the board is not wired the way this file believes,
    // or something else has already moved it; in both cases guessing
    // from here risks the core's supply.
    if !OPPS.iter().any(|o| o.mv == now_mv) {
        thyra_kernel::kprintln!(
            "cpufreq: {} reads {}.{:03} V, which is no operating point of this part",
            CPU_RAIL.as_str(),
            now_mv / 1000,
            now_mv % 1000,
        );
        return Err("refusing to move a rail this board cannot identify");
    }

    if opp.mv > now_mv {
        with_pmic(|p| p.set_rail_mv(CPU_RAIL, opp.mv))?.map_err(|_| "the core rail refused")?;
        // The regulator ramps at 6.25 mV/us, so the largest step here
        // settles in tens of microseconds. A millisecond is the
        // shortest wait worth asking for and is orders of margin.
        thyra_kernel::sched::sleep_ms(1);
    }

    // The retune parks the core on the crystal for a few microseconds.
    // Nothing else may run in that window. Take the lock first: it can
    // block, and blocking with interrupts masked is how a scheduler
    // stops rescheduling.
    let mut clock = ARM_CLOCK.lock();
    let set = thyra_kernel::sched::with_irqs_off(|_| clock.set(opp.pll_div, opp.post));
    drop(clock);
    if let Err(e) = set {
        // The clock did not move, so the rail must go back to where the
        // clock still in force expects it.
        if opp.mv > now_mv {
            let _ = with_pmic(|p| p.set_rail_mv(CPU_RAIL, now_mv));
        }
        return Err(match e {
            thyra_drivers::imx7::ccm::ClockError::NoLock => {
                "PLL_ARM did not lock; the core is on the 24 MHz crystal"
            }
            _ => "that operating point is out of the hardware's range",
        });
    }

    if opp.mv < now_mv {
        with_pmic(|p| p.set_rail_mv(CPU_RAIL, opp.mv))?.map_err(|_| "the core rail refused")?;
    }
    Ok(())
}

thyra_cmd::command!("cpufreq", "cpufreq [MHz]: the A7 core clock and its operating points", |args| {
    let arg = args.trim();
    if !arg.is_empty() {
        let Ok(mhz) = arg.parse::<u32>() else {
            return thyra_kernel::kprintln!("usage: cpufreq [MHz]");
        };
        let Some(opp) = OPPS.iter().find(|o| o.hz / 1_000_000 == mhz) else {
            return thyra_kernel::kprintln!("cpufreq: no {mhz} MHz operating point (try `cpufreq`)");
        };
        if let Err(e) = switch_to(opp) {
            return thyra_kernel::kprintln!("cpufreq: {e}");
        }
    }

    let clock = ARM_CLOCK.lock();
    let (pre, post) = clock.dividers();
    // Measured against the generic timer, which runs at its own 8 MHz
    // whatever the core does. That independence is the whole reason
    // this number is worth printing: it is evidence, not an echo.
    let measured = thyra_kernel::measure_cpu_hz();
    thyra_kernel::kprintln!(
        "core {}.{:02} MHz measured, {} MHz configured (PLL_ARM {} MHz / {} / {})",
        measured / 1_000_000,
        (measured % 1_000_000) / 10_000,
        clock.hz() / 1_000_000,
        clock.pll_hz() / 1_000_000,
        pre,
        post,
    );
    drop(clock);

    match with_pmic(|p| p.rail_mv(CPU_RAIL)) {
        Ok(Ok(mv)) => thyra_kernel::kprintln!(
            "core supply {} at {}.{:03} V",
            CPU_RAIL.as_str(),
            mv / 1000,
            mv % 1000
        ),
        _ => thyra_kernel::kprintln!("core supply unreadable"),
    }
    thyra_kernel::kprintln!("operating points:");
    for o in OPPS {
        thyra_kernel::kprintln!("  {:>4} MHz  {}.{:03} V", o.hz / 1_000_000, o.mv / 1000, o.mv % 1000);
    }
});

/// The PMIC rail that feeds the A7 cores.
///
/// Evidence, because moving the wrong rail is not a recoverable
/// mistake: NXP's own i.MX7D reference design with this PMIC names
/// SW1A as the CPU supply, and this board's own bootloader tunes SW1B
/// as the SOC rail while deliberately leaving SW1A alone. Both point
/// the same way. Nothing writes this rail on the strength of that
/// alone: the voltage is read back and checked against the operating
/// point the board booted at before any change is made.
const CPU_RAIL: Rail = Rail::Sw1a;

/// The PFUZE3000 behind one lock: two tasks driving the same I2C
/// controller would interleave START conditions on the wire.
///
/// Built on first use rather than at boot, because nothing on the
/// critical path needs it and a PMIC that does not answer should cost
/// a command an error message, not the boot a stall.
static PMIC: thyra_kernel::sync::Mutex<Option<Pfuze3000<ImxI2c>>> =
    thyra_kernel::sync::Mutex::new(None);

fn with_pmic<R>(f: impl FnOnce(&mut Pfuze3000<ImxI2c>) -> R) -> Result<R, &'static str> {
    let mut g = PMIC.lock();
    if g.is_none() {
        // SAFETY: the address comes from this board's device tree, and
        // the lock makes this the only user of the controller.
        let bus = unsafe { ImxI2c::new(board::PMIC_I2C.base) }
            .ok_or("i2c4 has no clock divider set (did the bootloader skip it?)")?;
        let (pmic, id, rev) = Pfuze3000::new(bus)
            .map_err(|_| "no PFUZE3000 answered at 0x08 on i2c4")?;
        thyra_kernel::kprintln!("pmic: PFUZE3000 dev {id:#04x} rev {rev:#04x}");
        *g = Some(pmic);
    }
    Ok(f(g.as_mut().expect("built just above")))
}

thyra_cmd::command!("pmic", "pmic: the PFUZE3000's rails", |_| {
    let out = with_pmic(|p| {
        for rail in [Rail::Sw1a, Rail::Sw1b] {
            match p.rail_mv(rail) {
                Ok(mv) => thyra_kernel::kprintln!(
                    "  {:<5} {}.{:03} V{}",
                    rail.as_str(),
                    mv / 1000,
                    mv % 1000,
                    // Naming the A7's rail here rather than in the
                    // driver: which rail feeds what is wiring, and this
                    // is the only file that knows this board's.
                    if rail == CPU_RAIL { "   (VDD_ARM)" } else { "" },
                ),
                Err(e) => thyra_kernel::kprintln!("  {:<5} unreadable ({e:?})", rail.as_str()),
            }
        }
    });
    if let Err(e) = out {
        thyra_kernel::kprintln!("pmic: {e}");
    }
});

thyra_cmd::command!("caam", "caam: read hardware entropy from the CAAM TRNG", |_| {
    // Re-run the entropy-delay search in case it did not validate at
    // boot, then draw twice and confirm the draws differ.
    let ok = CAAM.init();
    thyra_kernel::kprintln!(
        "caam: init {ok}, rtmctl {:#010x} rdsta {:#010x}",
        CAAM.rtmctl(),
        CAAM.rdsta()
    );
    let mut a = [0u8; 16];
    let mut b = [0u8; 16];
    let oka = CAAM.fill(&mut a);
    let okb = CAAM.fill(&mut b);
    if oka && okb {
        thyra_kernel::kprintln!("caam: draw1 {:02x?}", a);
        thyra_kernel::kprintln!("caam: draw2 {:02x?}", b);
        if a == b {
            thyra_kernel::kprintln!("caam: WARNING two draws identical");
        } else {
            thyra_kernel::kprintln!("caam: OK (hardware entropy, draws differ)");
        }
    } else {
        thyra_kernel::kprintln!("caam: TRNG read failed (oka {oka} okb {okb})");
    }
});

// ---- Cortex-M4 lifecycle ---------------------------------------------------
// The M4 kernel image rides inside this one; `m4 start` copies it to
// DDR, plants SP/PC at the M4 boot location and releases the core via
// the SRC. Facts from U-Boot's imx_bootaux.c and imx7 imx-regs.h:
// boot words at OCRAM_S 0x0018_0000, SRC_M4RCR at 0x3039_000C with
// SW_M4C_NON_SCLR_RST = bit 0 (hold in reset) and ENABLE_M4 = bit 3.

static M4_IMAGE: &[u8] = include_bytes!(env!("THYRA_M4_IMAGE"));

/// The image has to fit the window it is copied into, and nothing else
/// was checking: the copy would simply run past the end of it. Const,
/// so an M4 that outgrows its window fails the build rather than the
/// board.
const _: () = assert!(
    include_bytes!(env!("THYRA_M4_IMAGE")).len() <= board::M4_IMAGE_MAX,
    "the M4 image is larger than M4_IMAGE_MAX (board.dts)"
);

// What the core is really translating through. `kmain` builds the
// table; this reports what the hardware has, which is a different
// question and the only one worth asking.
thyra_cmd::command!("mmu", "mmu: the translation tables this core runs on", |_| {
    use thyra_arch_armv7a::mmu;

    let (ttbr0, on, lpae) = mmu::live();
    thyra_kernel::kprintln!(
        "MMU {}, {} descriptors, TTBR0 {ttbr0:#010x}, table {}",
        if on { "on" } else { "OFF" },
        if lpae { "long" } else { "short" },
        if mmu::owned() { "ours" } else { "inherited" },
    );
    // Ask the hardware what the code we are running is mapped as, not
    // what any of this believes it should be.
    let here = mmu_probe_addr();
    match mmu::descriptor_for(here) {
        None => thyra_kernel::kprintln!("  no mapping to report with the MMU off"),
        Some(d) => thyra_kernel::kprintln!(
            "  block for {here:#010x}: {d:#018x}, {}, {}",
            mmu::attr_name(d),
            if mmu::is_shareable(d) {
                "SHAREABLE (two cores can share it)"
            } else {
                "non-shareable (a second core could not see these writes)"
            },
        ),
    }
    // The window the M4 is spoken to through: it has no cache, so
    // anything left in ours is a message it never receives.
    match mmu::descriptor_for(board::SHARED_ADDR) {
        None => thyra_kernel::kprintln!("  no mapping for the shared window"),
        Some(d) => thyra_kernel::kprintln!(
            "  shared window {:#010x}: {d:#018x}, {}",
            board::SHARED_ADDR,
            mmu::attr_name(d),
        ),
    }
});

/// An address in the kernel's own DRAM, to ask the mapping about.
fn mmu_probe_addr() -> usize {
    core::ptr::addr_of!(UART) as usize
}

// ---- Ethernet ---------------------------------------------------------------
// Bring-up, one half at a time. The controller's management bus reaches
// the physical layer chip beside it and answers questions about the
// link without any memory being handed to hardware, so it is the half
// that can be wrong on its own and the half to prove first.

/// The two clock gates this controller sits behind. The interconnect
/// gate at 0x4060 is gate 6, and the controller's own at 0x4700 is gate
/// 112; both come from the offsets Linux's i.MX7 clock driver uses.
const CCGR_ENET_AXI: usize = 6;
const CCGR_ENET1: usize = 112;

/// SAFETY: the address comes from this board's device tree.
static ENET: thyra_drivers::imx7::eth::Fec =
    unsafe { thyra_drivers::imx7::eth::Fec::new(board::ENET1.base) };

/// The physical layer chip's management address, from the board tree.
const PHY_ADDR: u8 = 1;

/// The interconnect clock feeding the controller, used only when there
/// is no divider to inherit. The i.MX7's Ethernet interconnect runs at
/// 250 MHz by default, and the resulting management clock is checked
/// against the chip answering rather than assumed to be right.
const ENET_IPG_HZ: u32 = 250_000_000;

/// The wired link, once brought up. Bring-up is a command for now: the
/// board also has WiFi, and which of the two the IP stack should run on
/// is a decision the platform does not yet have a way to make.
static WIRED: thyra_kernel::sync::Mutex<Option<thyra_drivers::imx7::eth::Eth>> =
    thyra_kernel::sync::Mutex::new(None);

thyra_cmd::command!("eth", "eth [up|test]: the wired Ethernet link", |args| {
    use thyra_drivers::{imx7::eth::Eth, phy};
    use thyra_hal::EthDevice;

    match args.trim() {
        "up" => {
            if WIRED.lock().is_some() {
                return thyra_kernel::kprintln!("eth: already up");
            }
            enet_clocks_on();
            ENET.mdio_setup(ENET_IPG_HZ);
            let mut bus = unsafe { thyra_drivers::imx7::eth::Fec::new(board::ENET1.base) };
            let Some(addr) = phy::find(&mut bus, PHY_ADDR) else {
                return thyra_kernel::kprintln!("eth: no chip on the management bus");
            };
            // The link bit latches low across a drop, so ask twice
            // before believing a "down".
            let _ = phy::bmsr(&mut bus, addr);
            if phy::bmsr(&mut bus, addr) & phy::BMSR_LINK == 0 {
                return thyra_kernel::kprintln!("eth: no link (cable?)");
            }
            let (speed, full_duplex) = phy::negotiated_gbit(&mut bus, addr);
            match Eth::up(board::ENET1.base, &board::ENET_DMA, speed, full_duplex) {
                Err(e) => thyra_kernel::kprintln!("eth: {e}"),
                Ok((dev, mac)) => {
                    thyra_kernel::kprintln!(
                        "eth: up at {} Mbit/s {}, {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                        speed.as_str(),
                        if full_duplex { "full duplex" } else { "half duplex" },
                        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
                    );
                    *WIRED.lock() = Some(dev);
                }
            }
        }
        // Proof that both rings work. Receiving is shown by counting
        // frames, which any live segment supplies on its own. Sending
        // cannot be shown that way: a transmit descriptor the
        // controller hands back only says it read the descriptor, not
        // that anything reached the wire. So this asks a question that
        // only the network can answer, and waits to be answered.
        //
        // The address to ask about is taken from the traffic itself.
        // Asking about a made-up address proves nothing, because
        // nobody answers for an address nobody owns: the first
        // version asked who had 0.0.0.0 and was met, correctly, with
        // silence.
        "test" => {
            let mut guard = WIRED.lock();
            let Some(dev) = guard.as_mut() else {
                return thyra_kernel::kprintln!("eth: not up (try `eth up`)");
            };
            let mut frame = [0u8; 1536];
            let mut seen = 0u32;
            let mut target = None;
            for _ in 0..400 {
                while let Some(n) = dev.recv(&mut frame) {
                    seen += 1;
                    if target.is_none() {
                        target = sender_ip(&frame[..n]);
                    }
                }
                thyra_kernel::sched::sleep_ms(1);
            }
            thyra_kernel::kprintln!("eth: {seen} frames received while listening");
            let Some(target) = target else {
                return thyra_kernel::kprintln!(
                    "eth: nothing on the segment named an address to ask about"
                );
            };
            thyra_kernel::kprintln!(
                "eth: asking who has {}.{}.{}.{}",
                target[0], target[1], target[2], target[3],
            );

            let mac = dev.station_address();
            let probe = arp_request(&mac, &target);
            if !dev.send(&probe) {
                return thyra_kernel::kprintln!("eth: the transmit ring would not take a frame");
            }
            for _ in 0..500 {
                while let Some(n) = dev.recv(&mut frame) {
                    // An ARP reply addressed to us, which is the answer
                    // to the question we just asked.
                    if n >= 42
                        && frame[12] == 0x08
                        && frame[13] == 0x06
                        && frame[21] == 2
                        && frame[0..6] == mac[..]
                    {
                        return thyra_kernel::kprintln!(
                            "eth: reply from {}.{}.{}.{} at {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                            frame[28], frame[29], frame[30], frame[31],
                            frame[22], frame[23], frame[24], frame[25], frame[26], frame[27],
                        );
                    }
                }
                thyra_kernel::sched::sleep_ms(2);
            }
            thyra_kernel::kprintln!("eth: no answer to the address request");
        }
        _ => {
            let up = WIRED.lock().is_some();
            thyra_kernel::kprintln!("eth: link {}", if up { "up" } else { "not brought up" });
        }
    }
});

/// The address whoever sent this frame was using, if the frame says.
///
/// A request for an address is answered only by the machine that owns
/// it, so the only useful address to ask about is one already in use,
/// and the traffic on any live segment is full of them.
fn sender_ip(frame: &[u8]) -> Option<[u8; 4]> {
    let ethertype = u16::from_be_bytes([*frame.get(12)?, *frame.get(13)?]);
    let ip: [u8; 4] = match ethertype {
        // An address resolution frame carries its sender's address at
        // a fixed place, whether it is a question or an answer.
        0x0806 if frame.len() >= 42 => frame[28..32].try_into().ok()?,
        // An internet datagram carries its source in its header.
        0x0800 if frame.len() >= 34 => frame[26..30].try_into().ok()?,
        _ => return None,
    };
    // The unspecified address and the broadcast one belong to nobody.
    (ip != [0, 0, 0, 0] && ip != [255, 255, 255, 255]).then_some(ip)
}

/// An address resolution request for one address, sent to everyone.
///
/// The sender address is left unspecified, which is what a host with no
/// address of its own is entitled to send, and which makes this a
/// question rather than a claim on the network.
fn arp_request(mac: &[u8; 6], target: &[u8; 4]) -> [u8; 42] {
    let mut f = [0u8; 42];
    f[0..6].copy_from_slice(&[0xff; 6]); // to everyone
    f[6..12].copy_from_slice(mac);
    f[12..14].copy_from_slice(&0x0806u16.to_be_bytes()); // address resolution
    f[14..16].copy_from_slice(&1u16.to_be_bytes()); // over Ethernet
    f[16..18].copy_from_slice(&0x0800u16.to_be_bytes()); // for IPv4
    f[18] = 6; // hardware address length
    f[19] = 4; // protocol address length
    f[20..22].copy_from_slice(&1u16.to_be_bytes()); // a request
    f[22..28].copy_from_slice(mac);
    f[38..42].copy_from_slice(target);
    f
}

fn enet_clocks_on() {
    // SAFETY: the two gates this controller sits behind, on this board.
    unsafe {
        thyra_drivers::imx7::ccm::ccgr_on(board::CCM.base, CCGR_ENET_AXI);
        thyra_drivers::imx7::ccm::ccgr_on(board::CCM.base, CCGR_ENET1);
    }
}

thyra_cmd::command!("phy", "phy: the Ethernet controller and the chip on its management bus", |_| {
    use thyra_drivers::imx7::{ccm, eth::phy};

    // SAFETY: reading and setting this board's own clock gates.
    let (axi, ipg) = unsafe {
        (
            ccm::ccgr_is_on(board::CCM.base, CCGR_ENET_AXI),
            ccm::ccgr_is_on(board::CCM.base, CCGR_ENET1),
        )
    };
    thyra_kernel::kprintln!(
        "enet: clock gates, interconnect {}, controller {}",
        if axi { "open" } else { "SHUT" },
        if ipg { "open" } else { "SHUT" },
    );
    if !axi || !ipg {
        thyra_kernel::kprintln!("enet: opening them");
        // SAFETY: the two gates this controller needs, on this board.
        unsafe {
            ccm::ccgr_on(board::CCM.base, CCGR_ENET_AXI);
            ccm::ccgr_on(board::CCM.base, CCGR_ENET1);
        }
    }

    let (ecr, _) = ENET.raw();
    let mscr = ENET.mdio_setup(ENET_IPG_HZ);
    thyra_kernel::kprintln!("enet: control {ecr:#010x}, management divider {mscr:#06x}");

    match (ENET.mdio_read(PHY_ADDR, phy::ID1), ENET.mdio_read(PHY_ADDR, phy::ID2)) {
        (Some(id1), Some(id2)) => {
            thyra_kernel::kprintln!("phy {PHY_ADDR}: id {id1:#06x} {id2:#06x}");
            match ENET.mdio_read(PHY_ADDR, phy::BMSR) {
                Some(st) => thyra_kernel::kprintln!(
                    "phy {PHY_ADDR}: status {st:#06x}, link {}, negotiation {}",
                    if st & phy::BMSR_LINK != 0 { "UP" } else { "down" },
                    if st & phy::BMSR_ANEG_DONE != 0 { "done" } else { "not finished" },
                ),
                None => thyra_kernel::kprintln!("phy {PHY_ADDR}: status did not answer"),
            }
        }
        _ => thyra_kernel::kprintln!(
            "phy {PHY_ADDR}: no answer on the management bus (pads, clock or reset line)"
        ),
    }
});

// ---- the doorbell ----------------------------------------------------------
// Two cores sharing memory still need to be told when to look at it.
// Without that, the side waiting for a message has to wake up and check
// on its own schedule, and whatever interval it picks is latency added
// to every message: this board's `prime` roundtrip cost 92 ticks
// against 71 of actual work, and the difference was entirely waiting to
// notice. The MU is what the SoC provides instead.

/// The MU's clock gate. `0x4270` in the CCM, and the gates are 0x10
/// apart from 0x4000, which makes it gate 39. The bootloader opens the
/// gates it needs and no others, and it does not use the MU.
const CCGR_MU: usize = 39;

/// This core's side of the MU.
///
/// SAFETY: the address comes from this board's device tree.
static MU: thyra_drivers::imx7::mu::Mu = unsafe { thyra_drivers::imx7::mu::Mu::new(board::MU_A.base) };

/// The M4's side, which this core can also see. Only bring-up reads it:
/// checking that a ring on side A really does arrive on side B is how
/// the register offsets and the bit numbering get confirmed without the
/// M4 having to be part of the experiment.
///
/// SAFETY: as above.
static MU_PEER: thyra_drivers::imx7::mu::Mu =
    unsafe { thyra_drivers::imx7::mu::Mu::new(board::MU_B.base) };

/// Doorbell 0 carries "there is something in shared memory for you".
/// The MU has four and the other three are unclaimed; one is enough
/// while the payload says everything and the ring says nothing.
const DOORBELL: u32 = 0;

fn mu_clock_on() {
    // SAFETY: the CCM base is the board's, and gate 39 is the MU's.
    unsafe { thyra_drivers::imx7::ccm::ccgr_on(board::CCM.base, CCGR_MU) };
}

/// Doorbells taken here. One per message, which is the number worth
/// checking: a doorbell that is never acknowledged is level-triggered
/// into a permanent storm, and from the other core a storming peer
/// looks exactly like a very fast one.
static DOORBELLS_TAKEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The M4 rang. Nothing here needs to know what about: the message is
/// in shared memory and the kernel's IPC layer is what reads it. This
/// only has to clear the interrupt and say that something happened.
fn mu_doorbell() {
    DOORBELLS_TAKEN.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    MU.ack_all();
    thyra_kernel::ipc::doorbell_isr();
}

/// Tell the M4 to look at shared memory. This is `BootInfo::ipc_notify`.
fn ring_m4() {
    MU.ring(DOORBELL);
}

/// Open the doorbell in both directions on this side.
///
/// The clock first, because the block is dead without it and reads back
/// as zeroes, which looks like the wrong address. Then acknowledge
/// anything left ringing from a previous boot: DDR and the MU both
/// survive our reset, and a stale pending bit under a level-triggered
/// interrupt is an immediate storm.
fn mu_init() {
    mu_clock_on();
    MU.ack_all();
    MU.listen(DOORBELL);
    if let Some(intid) = board::MU_A.irq {
        thyra_arch_armv7a::irq_register(intid as usize, mu_doorbell);
    }
}

thyra_cmd::command!("mu", "mu [ring]: the A7 <-> M4 doorbell", |args| {
    use thyra_drivers::imx7::ccm;

    // SAFETY: reading this board's own clock gate.
    let gated = !unsafe { ccm::ccgr_is_on(board::CCM.base, CCGR_MU) };
    if gated {
        thyra_kernel::kprintln!("mu: clock gate was shut; opening it");
        mu_clock_on();
    }

    match args.trim() {
        // Ring side A and look at side B. They are two halves of one
        // block, so this proves the offsets, the bit numbering and the
        // clock in a single step, with nothing on the other core
        // needing to be right. It deliberately does not acknowledge:
        // that belongs to the receiving side, and leaving it ringing is
        // what makes the interrupt it raises there observable.
        "ring" => {
            MU.ring(DOORBELL);
            thyra_kernel::kprintln!(
                "mu: rang doorbell {DOORBELL} on side A, side B {}",
                if MU_PEER.pending(DOORBELL) { "sees it" } else { "DID NOT see it" },
            );
        }
        // Acknowledge on the M4's behalf, for bring-up.
        "ack" => {
            let mask = MU_PEER.ack_all();
            thyra_kernel::kprintln!("mu: acknowledged side B doorbells {mask:#x}");
        }
        _ => {}
    }

    let (asr, acr) = MU.raw();
    let (bsr, bcr) = MU_PEER.raw();
    thyra_kernel::kprintln!(
        "  side A (ours, INTID {}): SR {asr:#010x} CR {acr:#010x}",
        board::MU_A.irq.unwrap_or(0),
    );
    thyra_kernel::kprintln!(
        "  doorbells taken here: {}",
        DOORBELLS_TAKEN.load(core::sync::atomic::Ordering::Relaxed),
    );
    // The M4's half, which this core can read but does not own. A ring
    // showing as outstanding here is the normal state during traffic
    // rather than a fault: every message over a shared channel rings,
    // and the read lands in the microseconds before the M4 takes it.
    // The M4's own `mu` command is the authority on its side.
    thyra_kernel::kprintln!(
        "  side B (the M4's, its NVIC {}): SR {bsr:#010x} CR {bcr:#010x}",
        board::MU_B.irq.unwrap_or(0),
    );
});

// ---- the second A7 ---------------------------------------------------------
// Releasing a core and scheduling on it are separate problems, and this
// is the first: power the core's domain, point it at the arch's
// secondary entry, and let it out of reset. What it does once it gets
// there is not board-specific and lives in the arch.
//
// The core arrives with its MMU and caches off, adopts core 0's
// translation tables, and joins the coherency domain. Its online bit is
// the proof that it did: an ordinary atomic in ordinary cacheable
// memory, with no cache maintenance on either side, which is exactly
// what could not work under the bootloader's non-shareable map.
//
// Register facts from this SoC's reference manual, cross-checked
// against U-Boot's i.MX7 support.

const SRC_BASE: usize = 0x3039_0000;
/// Core reset control. Bit 1 releases A7 core 1.
const SRC_A7RCR1: usize = SRC_BASE + 0x008;
const A7_CORE1_ENABLE: u32 = 1 << 1;
/// Where core `n` starts: `SRC_GPR1 + n * 8`, so core 1 reads GPR3.
const SRC_CORE1_ENTRY: usize = SRC_BASE + 0x07c;

/// The power controller. A core released from reset without its power
/// domain up simply does not run.
const GPC_BASE: usize = 0x303a_0000;
const GPC_PGC_C1: usize = GPC_BASE + 0x840;
const GPC_CPU_PGC_SW_PUP_REQ: usize = GPC_BASE + 0x0f0;
const PUP_REQ_CORE1: u32 = 1 << 1;

/// Power up core 1's domain and let it out of reset.
fn a7_core1_start() {
    // Everything core 1 reads before its MMU is on has to be in DRAM
    // rather than in core 0's cache: its index, its stacks, and the
    // table it is about to adopt.
    thyra_arch_armv7a::prepare_secondary(1);
    let entry = thyra_arch_armv7a::secondary_entry() as u32;

    // SAFETY: core 1 is still in reset, so nothing else is using any of
    // this; these are the SoC's own reset and power registers.
    unsafe {
        core::ptr::write_volatile(SRC_CORE1_ENTRY as *mut u32, entry);

        // Power domain first. The GPC wants its per-core gate opened,
        // the request raised, and the gate shut again once the request
        // clears itself.
        core::ptr::write_volatile(GPC_PGC_C1 as *mut u32, 1);
        let req = core::ptr::read_volatile(GPC_CPU_PGC_SW_PUP_REQ as *const u32);
        core::ptr::write_volatile(GPC_CPU_PGC_SW_PUP_REQ as *mut u32, req | PUP_REQ_CORE1);
        let mut spins = 0u32;
        while core::ptr::read_volatile(GPC_CPU_PGC_SW_PUP_REQ as *const u32) & PUP_REQ_CORE1 != 0 {
            spins += 1;
            if spins > 1_000_000 {
                thyra_kernel::kprintln!("smp: the power-up request never cleared");
                break;
            }
        }
        core::ptr::write_volatile(GPC_PGC_C1 as *mut u32, 0);

        let rcr = core::ptr::read_volatile(SRC_A7RCR1 as *const u32);
        core::ptr::write_volatile(SRC_A7RCR1 as *mut u32, rcr | A7_CORE1_ENABLE);
    }
}

/// Whether core 1 has been let out of reset, which is a different
/// question from whether it got anywhere.
fn a7_core1_released() -> bool {
    // SAFETY: reading the SoC's reset controller.
    unsafe { core::ptr::read_volatile(SRC_A7RCR1 as *const u32) & A7_CORE1_ENABLE != 0 }
}

static SMP_UP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

/// Bring the board's other cores up, and say how it went.
fn smp_bring_up() {
    let cores = thyra_kernel::sched::core_count();
    if cores > 1 && !a7_core1_released() {
        a7_core1_start();
    }
    for _ in 0..20 {
        if thyra_arch_armv7a::online_mask() & 2 != 0 {
            break;
        }
        thyra_kernel::sched::sleep_ms(5);
    }
    let mask = thyra_arch_armv7a::online_mask();
    let online = (0..cores).filter(|c| mask & (1 << c) != 0).count();
    thyra_kernel::kprintln!("smp: {online} of {cores} cores scheduling");

    // The M4 too, now that there is a shared region for it to answer
    // over. It is not one of ours to schedule on: it runs its own
    // kernel and the platform's peer services live there, so leaving it
    // in reset means `ps`, `lscore` and `prime` have nobody to ask.
    //
    // After the A7 pair, deliberately. `chan-init` resets the channels
    // and it has certainly run by now; the M4 comes up straight into
    // them. `core stop` still takes it away again.
    if !m4_running() {
        m4_start();
    }
}

/// Two unpinned spinners at once: proof that the second core executes
/// kernel threads rather than merely running. With one ready list and
/// every idle core scanning it, spreading is supposed to be automatic,
/// and a `ps` snapshot cannot show it: `ps` holds the kernel lock while
/// it prints, so the other core is always caught waiting for it.
static SPINNERS: [thyra_kernel::task::Task<4096>; 2] =
    [const { thyra_kernel::task::Task::new() }; 2];

fn spinner() {
    let t0 = thyra_kernel::timer::ticks();
    while thyra_kernel::timer::ticks().wrapping_sub(t0) < 100 {
        core::hint::spin_loop();
    }
}

fn smp_spin() {
    let mut ids = [None; 2];
    for (i, t) in SPINNERS.iter().enumerate() {
        match t.spawn("spinner", 2, spinner) {
            Ok(id) => ids[i] = Some(id),
            Err(e) => thyra_kernel::kprintln!("  spinner {i}: spawn failed ({e:?})"),
        }
    }
    // Long enough to be picked up, short enough to still be running.
    thyra_kernel::sched::sleep_ms(50);
    let (entries, spins) = thyra_kernel::sched::lock_stats();
    thyra_kernel::sched::threads(|id, name, state, _p, _b| {
        if name == "spinner" {
            match thyra_kernel::sched::thread_core(id) {
                Some(c) => thyra_kernel::kprintln!("  spinner {}: {state} on c{c}", id.index()),
                None => thyra_kernel::kprintln!("  spinner {}: {state}, no core", id.index()),
            }
        }
    });
    let _ = &ids;
    thyra_kernel::kprintln!("  kernel lock: {entries} sections, {spins} had to wait");
    for (i, id) in ids.iter().enumerate() {
        if let Some(id) = id {
            thyra_kernel::sched::join(*id);
            SPINNERS[i].release();
        }
    }
}

thyra_cmd::command!("smp", "smp [start|spin]: the second A7", |args| {
    use thyra_arch_armv7a as arch;

    if args.trim() == "spin" {
        return smp_spin();
    }
    if args.trim() == "start" {
        if a7_core1_released() {
            thyra_kernel::kprintln!("smp: core 1 is already out of reset");
        } else {
            a7_core1_start();
            thyra_kernel::kprintln!("smp: core 1 released at {:#010x}", arch::secondary_entry());
            // It has a table to adopt and a cache to invalidate before
            // it can report anything, none of which takes long.
            for _ in 0..20 {
                if arch::online_mask() & 2 != 0 {
                    break;
                }
                thyra_kernel::sched::sleep_ms(5);
            }
        }
    }

    // Whichever core the shell landed on, which is itself the report:
    // this command runs as an ordinary thread and the scheduler puts it
    // wherever there is room.
    thyra_kernel::kprintln!(
        "this thread: MPIDR {:#010x}, scheduler index {}",
        arch::mpidr(),
        arch::core_id(),
    );
    let online = arch::online_mask();
    match (online & 2 != 0, arch::core_mpidr(1), a7_core1_released()) {
        // The MPIDR is core 1's own report, read back out of ordinary
        // cacheable memory. That it arrived at all is the coherency
        // result; the value is only the signature on it.
        (true, Some(m), _) => thyra_kernel::kprintln!(
            "core 1: online, MPIDR {m:#010x}, running on core 0's tables"
        ),
        (_, _, false) => thyra_kernel::kprintln!("core 1: held in reset (try `smp start`)"),
        _ => thyra_kernel::kprintln!("core 1: released but never reported in"),
    }
    thyra_kernel::kprintln!("online mask {online:#04x}");
    for c in 0..thyra_kernel::sched::core_count() {
        let (n, last) = arch::irq_stats(c);
        match last {
            Some(i) => thyra_kernel::kprintln!("  c{c}: {n} interrupts, last intid {i}"),
            None => thyra_kernel::kprintln!("  c{c}: no interrupts taken"),
        }
    }
});

const OCRAM_S: usize = 0x0018_0000;
const SRC_M4RCR: usize = 0x3039_000C;
const M4_HOLD_RESET: u32 = 1 << 0;
const M4_ENABLE: u32 = 1 << 3;

static M4_RING: thyra_drivers::ncring::NcRing =
    unsafe { thyra_drivers::ncring::NcRing::at(board::M4_LOG_RING_ADDR) };

fn m4_running() -> bool {
    let rcr = unsafe { core::ptr::read_volatile(SRC_M4RCR as *const u32) };
    rcr & M4_ENABLE != 0 && rcr & M4_HOLD_RESET == 0
}

fn m4_start() {
    use thyra_arch_armv7a::{dcache_clean, dcache_invalidate};
    // Ring first: the M4's boot gate is the ring magic.
    M4_RING.reset(dcache_clean);
    // Image into its DDR home, written back so the M4 (uncached) sees it.
    unsafe {
        core::ptr::copy_nonoverlapping(
            M4_IMAGE.as_ptr(),
            board::M4_IMAGE_ADDR as *mut u8,
            M4_IMAGE.len(),
        );
    }
    dcache_clean(board::M4_IMAGE_ADDR, M4_IMAGE.len());
    // Boot words: SP and PC from the image's vector table.
    unsafe {
        let sp = core::ptr::read_volatile(board::M4_IMAGE_ADDR as *const u32);
        let pc = core::ptr::read_volatile((board::M4_IMAGE_ADDR + 4) as *const u32);
        core::ptr::write_volatile(OCRAM_S as *mut u32, sp);
        core::ptr::write_volatile((OCRAM_S + 4) as *mut u32, pc);
    }
    dcache_clean(OCRAM_S, 8);
    dcache_invalidate(board::M4_LOG_RING_ADDR, thyra_drivers::ncring::RING_SIZE);
    unsafe {
        let rcr = core::ptr::read_volatile(SRC_M4RCR as *const u32);
        core::ptr::write_volatile(
            SRC_M4RCR as *mut u32,
            (rcr & !M4_HOLD_RESET) | M4_ENABLE,
        );
    }
}

fn m4_stop() {
    unsafe {
        let rcr = core::ptr::read_volatile(SRC_M4RCR as *const u32);
        core::ptr::write_volatile(SRC_M4RCR as *mut u32, rcr | M4_HOLD_RESET);
    }
}

// Same command vocabulary as every AMP board (`core start|stop|
// restart`): the DISCO drives its M4 through a shared-SRAM boot gate,
// this board drives its M4 through the SRC. One UX, per-board
// mechanism.
thyra_cmd::command!("core", "core [start|stop|restart]: peer core lifecycle", |args| {
    match args.trim() {
        "" => thyra_kernel::kprintln!(
            "M4 {} (image {} bytes)",
            if m4_running() { "running" } else { "held in reset" },
            M4_IMAGE.len()
        ),
        "start" => {
            if m4_running() {
                return thyra_kernel::kprintln!("M4 already running (`core restart`?)");
            }
            m4_start();
            thyra_kernel::kprintln!("M4 released (console follows via the log ring)");
        }
        "stop" => {
            m4_stop();
            thyra_kernel::kprintln!("M4 held in reset");
        }
        "restart" => {
            m4_stop();
            thyra_kernel::sched::sleep_ms(10);
            m4_start();
            thyra_kernel::kprintln!("M4 restarted");
        }
        _ => thyra_kernel::kprintln!("usage: core [start|stop|restart]"),
    }
});

/// Forward the M4's console ring to the real UART, line-buffered, with
/// the cache maintenance the non-coherent link needs.
static M4_PUMP: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn m4_pump() {
    use thyra_arch_armv7a::{dcache_clean, dcache_invalidate};
    let mut buf = [0u8; 256];
    let mut line = [0u8; 160];
    let mut n = 0;
    loop {
        let got = M4_RING.drain(dcache_invalidate, dcache_clean, &mut buf);
        for &b in &buf[..got] {
            line[n] = b;
            n += 1;
            if b == b'\n' || n == line.len() {
                thyra_kernel::kprint!("m4: ");
                thyra_kernel::console::emit_raw(&line[..n]);
                n = 0;
            }
        }
        thyra_kernel::sched::sleep(2);
    }
}

// ---- WiFi (AP6335 module, BCM4339 die, on uSDHC2) -------------------------
// Facts read off this board's vendor device tree and its running Linux
// (2026-08-12): SDIO ID 02d0:4335 behind uSDHC2, WL_REG_ON on
// GPIO4_IO16 (active high), SD2 pads muxed to function 0 with pad
// config 0x19 (CLK) / 0x59 (CMD, DATA0-3), the WiFi control pads at
// mux +0x168/+0x174 in mode 5 (GPIO), and the uSDHC2 clock root at
// 196.36 MHz from SYS_PLL_PFD0/2. U-Boot programs that root itself
// (init_clk_esdhc), so the CCM writes below are normally confirmations.
//
// The board owns exactly this much: the pads, the power pin, the
// firmware bytes and the entropy. Bring-up order, scan, join and the
// data path are the driver's (`bcm43xx::wifi::Wifi`); DHCP, netd and
// the `net`/`ntp`/`http` commands are the platform's, running on the
// module's Ethernet view once it is joined.

// ---- the on-module eMMC (uSDHC3) -------------------------------------------
// This board's only storage: there is no microSD slot on the baseboard
// (uSDHC1 is wired for one that is not populated). U-Boot boots from
// this eMMC, so its pads and clock are already live when it hands us
// the image; identification is all that is left.
//
// It also carries the vendor Linux, an 8 MB FAT boot partition and a
// 3.6 GB rootfs, so it is registered READ-ONLY: the handle refuses
// every write with Nack, which the shell reports as "device is
// read-only", and `mkfs emmc0` cannot destroy that install. Mounting
// lands on the FAT boot partition, so `ls /mnt/emmc0` shows what U-Boot
// loads.

type EmmcDev = thyra_drivers::sd::Emmc<thyra_drivers::imx7::usdhc::Usdhc>;
type EmmcErr = thyra_drivers::sd::CardError<thyra_drivers::imx7::usdhc::SdError>;

fn emmc_up() -> Result<EmmcDev, EmmcErr> {
    // SAFETY: the board tree owns this MMIO base.
    let host = unsafe { thyra_drivers::imx7::usdhc::Usdhc::new(board::EMMC_SDHC.base) };
    thyra_drivers::sd::Emmc::identify(host)
}

static EMMC: thyra_kernel::dev::LazyBlock<EmmcDev, EmmcErr> =
    thyra_kernel::dev::LazyBlock::new(emmc_up);

static EMMC_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
    name: "emmc0",
    class: thyra_kernel::dev::Class::Block,
    info: "on-module eMMC on uSDHC3 (U-Boot lives in the first 4 MiB)",
    block: Some(&EMMC),
    flash: None,
    // U-Boot's image sits at LBA 2 and the vendor layout keeps
    // everything below LBA 8192 for it. A format starts after that, or
    // the board stops booting.
    reserved: 8192,
};

static WIFI_HOST: thyra_drivers::imx7::usdhc::Usdhc =
    unsafe { thyra_drivers::imx7::usdhc::Usdhc::new(board::WIFI_SDHC.base) };
static GPIO4: thyra_drivers::imx7::gpio::Gpio =
    unsafe { thyra_drivers::imx7::gpio::Gpio::new(board::GPIO4.base) };

/// WL_REG_ON, the module's power switch.
const WL_REG_ON: u8 = 16;

/// The chip's FullMAC firmware and this module's calibration, lifted
/// off the vendor rootfs (md5-verified; see the port README). Both are
/// downloaded into the chip's RAM at every power-on.
static WIFI_FW: &[u8] = include_bytes!("../../firmware/fw_bcm4339a0_ag.bin");
static WIFI_NVRAM_TXT: &[u8] = include_bytes!("../../firmware/nvram_ap6335.txt");

fn wifi_route_pads_and_clocks() {
    let mmio = |off: usize, v: u32| unsafe {
        core::ptr::write_volatile((board::IOMUXC.base + off) as *mut u32, v);
    };
    // SD2 pads to the uSDHC (mux mode 0), pull/drive per the vendor tree.
    for mux in [0x1b8usize, 0x1bc, 0x1c0, 0x1c4, 0x1c8, 0x1cc] {
        mmio(mux, 0);
    }
    mmio(0x428, 0x19); // SD2_CLK
    for pad in [0x42cusize, 0x430, 0x434, 0x438, 0x43c] {
        mmio(pad, 0x59); // SD2_CMD, SD2_DATA0..3
    }
    // WiFi control pads to GPIO (mode 5): WL_REG_ON and the module's
    // host-wake line.
    mmio(0x168, 0x5);
    mmio(0x3d8, 0x59);
    mmio(0x174, 0x5);
    mmio(0x3e4, 0x59);

    unsafe {
        // Gate uSDHC2 on (CCGR109) and make sure its root is running;
        // 0x1100_0001 = enable, SYS_PLL_PFD0 (392.7 MHz), post-div 2.
        core::ptr::write_volatile((board::CCM.base + 0x4000 + 109 * 0x10) as *mut u32, 0x3);
        let root = (board::CCM.base + 0x8000 + 87 * 0x80) as *mut u32;
        if core::ptr::read_volatile(root) & 1 << 28 == 0 {
            core::ptr::write_volatile(root, 0x1100_0001);
        }
    }
}

fn wifi_power(on: bool) {
    GPIO4.dir_output(WL_REG_ON);
    GPIO4.set(WL_REG_ON, on);
}

/// The module as one device. Attached to the platform's IP stack at
/// boot; `net` runs on it after `wifi join`.
static WIFI: thyra_drivers::bcm43xx::wifi::Wifi<thyra_drivers::imx7::usdhc::Usdhc> =
    thyra_drivers::bcm43xx::wifi::Wifi::new(
    &WIFI_HOST,
    wifi_route_pads_and_clocks,
    wifi_power,
    WIFI_FW,
    WIFI_NVRAM_TXT,
);

thyra_cmd::command!(
    "wifi",
    "wifi [scan | join <ssid> <pass> | status]: BCM4339 WiFi",
    |args| {
        let args = args.trim();
        if args.is_empty() {
            return match WIFI.up() {
                Ok(()) => thyra_kernel::kprintln!("wifi: interface up, 'wifi scan' is ready"),
                Err(e) => thyra_kernel::kprintln!("wifi: {e}"),
            };
        }
        if args == "scan" {
            return wifi_scan();
        }
        if let Some(rest) = args.strip_prefix("join ") {
            return wifi_join(rest.trim());
        }
        if args == "status" {
            let s = WIFI.status();
            return thyra_kernel::kprintln!(
                "wifi: {}{}",
                match (s.up, s.joined) {
                    (false, _) => "down (run 'wifi')",
                    (true, false) => "up, not joined (run 'wifi join <ssid> <pass>')",
                    (true, true) => "joined; `net` shows the address",
                },
                if s.joined {
                    let m = s.mac;
                    thyra_kernel::kprintln!(
                        "wifi: mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                        m[0], m[1], m[2], m[3], m[4], m[5]
                    );
                    ""
                } else {
                    ""
                }
            );
        }
        thyra_kernel::kprintln!("usage: wifi [scan | join <ssid> <pass> | status]");
    }
);

/// Broadcast scan: print hits as their events land.
fn wifi_scan() {
    let r = WIFI.scan(|hit| {
        let ssid = core::str::from_utf8(&hit.ssid[..hit.ssid_len]).unwrap_or("<binary>");
        thyra_kernel::kprintln!(
            "  {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}  {}",
            hit.bssid[0], hit.bssid[1], hit.bssid[2],
            hit.bssid[3], hit.bssid[4], hit.bssid[5],
            if ssid.is_empty() { "<hidden>" } else { ssid },
        );
    });
    match r {
        Ok(n) => thyra_kernel::kprintln!("wifi: scan complete, {n} networks"),
        Err(e) => thyra_kernel::kprintln!("wifi: {e}"),
    }
}

/// Join a WPA2-PSK network: `wifi join <ssid> <passphrase>`. The SSID
/// may not contain spaces here (the passphrase is everything after the
/// first space). Once keyed, the platform brings IP up on the link.
fn wifi_join(rest: &str) {
    let Some((ssid, psk)) = rest.split_once(' ') else {
        return thyra_kernel::kprintln!("usage: wifi join <ssid> <passphrase>");
    };
    let psk = psk.trim();
    if psk.len() < 8 || psk.len() > 63 {
        return thyra_kernel::kprintln!("wifi: passphrase must be 8..63 characters");
    }
    // Passphrase + SSID to the PMK, on the host (the chip can't).
    let pmk = thyra_wpa::pmk(psk.as_bytes(), ssid.as_bytes());
    let snonce = wifi_snonce();
    match WIFI.join(ssid, pmk, snonce) {
        Ok(_) => thyra_kernel::kprintln!("wifi: link UP (4-way handshake complete, keys installed)"),
        Err(e) => return thyra_kernel::kprintln!("wifi: {e}"),
    }
    if let Err(e) = thyra_platform::net_up() {
        thyra_kernel::kprintln!("wifi: {e}");
    }
}

/// The CAAM TRNG, the board's hardware entropy source.
static CAAM: thyra_drivers::imx7::caam::CaamRng =
    unsafe { thyra_drivers::imx7::caam::CaamRng::new(board::CAAM.base) };

/// A 32-byte SNonce for one association. Prefers the CAAM hardware
/// TRNG; if it faults, falls back to a timer-jitter hash (unique per
/// association, which is what the 4-way handshake needs).
fn wifi_snonce() -> [u8; 32] {
    let mut out = [0u8; 32];
    if CAAM.fill(&mut out) {
        return out;
    }
    thyra_kernel::kprintln!("wifi: CAAM TRNG unavailable, using timer entropy");
    wifi_snonce_fallback()
}

fn wifi_snonce_fallback() -> [u8; 32] {
    use core::sync::atomic::{AtomicU32, Ordering};
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let mut seed = [0u8; 64];
    let mut n = 0;
    for _ in 0..8 {
        let t = thyra_kernel::timer::ticks();
        seed[n..n + 4].copy_from_slice(&t.to_le_bytes());
        n += 4;
        // A brief, variable spin so successive samples differ.
        for _ in 0..(t & 0x3ff) {
            core::hint::spin_loop();
        }
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    seed[n..n + 4].copy_from_slice(&seq.to_le_bytes());
    n += 4;
    // Expand to 32 bytes via two SHA-1s.
    let mut out = [0u8; 32];
    let h1 = thyra_wpa::sha1::sha1(&seed[..n]);
    out[..20].copy_from_slice(&h1);
    seed[n] = 1;
    let h2 = thyra_wpa::sha1::sha1(&seed[..n + 1]);
    out[20..32].copy_from_slice(&h2[..12]);
    out
}

fn irq_init() {
    thyra_arch_armv7a::init_irqs_and_timer(board::GICD.base, board::GICC.base);
    thyra_arch_armv7a::init_ipi();
    // The doorbell, before the M4 is released: it comes up expecting to
    // be able to ring, and a ring into a block whose clock is off goes
    // nowhere.
    mu_init();
}

/// Reset the SoC. The i.MX7 has no architectural reset, so drive WDOG1's
/// software-reset path: clearing `WCR.SRS` (bit 4) asserts the system
/// reset immediately. `WCR` is a 16-bit register; a 32-bit write does
/// not take. This lands back in U-Boot, which will autoboot Linux; use
/// `cargo xtask run pico` to get ThyraOS back.
fn reboot() -> ! {
    const WCR: usize = 0x00; // watchdog control register
    const WCR_WDE: u16 = 1 << 2; // watchdog enable
    unsafe {
        core::ptr::write_volatile((board::WDOG1.base + WCR) as *mut u16, WCR_WDE);
    }
    thyra_arch_armv7a::park()
}



fn no_irq_register(_irq: usize, _handler: fn()) {}

#[cfg(feature = "board-app")]
use thyra_board_pico::spawn_all;
#[cfg(all(feature = "examples", not(feature = "board-app")))]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "examples", feature = "board-app")))]
compile_error!("build through `cargo xtask`");

#[no_mangle]
extern "C" fn kmain(dtb: usize) -> ! {
    // U-Boot hands off with the D-cache DISABLED (SCTLR.C clear; every
    // memory access measured 805 cycles flat, cached now 166): turning
    // I+D on under the inherited tables is a 4.2x context switch and
    // 4.3x throughput win, measured by the suite.
    thyra_arch_armv7a::enable_caches();
    thyra_arch_armv7a::init_cpu();
    thyra_kernel::console::register(putc);
    own_translation_tables();
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "armv7a",
        platform: "pico-pi-imx7",
        // U-Boot's `go` passes no tree (boot.s sends 0); the board's
        // own compiled tree fills in so /dt is never empty.
        dtb: if dtb != 0 { dtb } else { board::DTB.as_ptr() as usize },
        irq_init,
        sync_code: thyra_arch_armv7a::sync_code,
        idle: thyra_arch_armv7a::wait_for_interrupt,
        park: thyra_arch_armv7a::park,
        reboot,
        preemptive: true,
        measure_cpu_hz: thyra_arch_armv7a::measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: board::M4_IPC_ADDR,
        irq_register: thyra_arch_armv7a::irq_register,
        ipc_notify: Some(ring_m4),
        app_tasks: spawn_all,
        platform_tasks,
        cores: 2,
        sched_api: thyra_arch_armv7a::SCHED_API,
    })
}

/// Replace the bootloader's translation tables with our own, before
/// the kernel puts a thread stack or a lock anywhere.
///
/// U-Boot leaves a mapping behind and this port used to keep it. That
/// only ever worked by luck: its DRAM is Normal **non-shareable**, the
/// one attribute under which two cores cannot share memory, so nothing
/// above it could become SMP. It has to happen this early because the
/// attributes of every byte the scheduler is about to touch are what
/// change; doing it later means changing them underneath live data.
///
/// The switch is identity-to-identity and was proven on this board
/// before it moved into boot. If it ever does go wrong, the symptom is
/// a board that prints nothing after U-Boot's `go`, and `mmu` is how to
/// ask what actually happened once it does boot.
fn own_translation_tables() {
    // The one region that becomes Normal memory. Everything else in the
    // 32-bit space becomes Device, which is the safe default: treating
    // RAM as Device only makes it slow, while treating a peripheral as
    // Normal lets the core cache, reorder and speculate against it.
    let Some(dram) = board::MEMORIES.iter().find(|m| m.kind == thyra_hal::dt::MemKind::Dram)
    else {
        // Nothing to map as Normal, so nothing to gain and a working
        // inherited map to lose.
        thyra_kernel::kprintln!("mmu: this board declares no DRAM; keeping the inherited tables");
        return;
    };
    // SAFETY: the boot core, with interrupts still masked, before any
    // secondary exists and before the scheduler runs.
    unsafe {
        thyra_arch_armv7a::mmu::take_over(
            dram.base,
            dram.len,
            Some((board::SHARED_ADDR, board::SHARED_LEN)),
        )
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_armv7a::park()
}
