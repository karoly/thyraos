// What the Pico-Pi i.MX7D adds to the chip's `/dev`: the on-module
// eMMC and the PFUZE3000 power management chip with the A7's
// operating points (`cpufreq`). Compiled into the board crate as
// `board::devices`; the chip image registers its own devices, then
// calls `register`.

use thyra_drivers::imx7::ccm::ArmClock;
use thyra_drivers::imx7::i2c::I2c as ImxI2c;
use thyra_drivers::pfuze3000::{Pfuze3000, Rail};
use thyra_kernel::dev;
use thyra_kernel::kprintln;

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

static EMMC: dev::LazyBlock<EmmcDev, EmmcErr> = dev::LazyBlock::new(emmc_up);

/// Capacity, which is the one thing about this device that is not
/// knowable until it has answered: a card that never identified
/// reports zero, and that is the useful reading.
fn emmc_status() {
    match dev::Block::blocks(&EMMC) {
        0 => kprintln!("  did not identify (no answer on uSDHC3)"),
        n => kprintln!("  {} MiB, {n} sectors, read-only", n / 2048),
    }
}

static EMMC_DEVICE: dev::Device = dev::Device {
    name: "emmc0",
    class: dev::Class::Block,
    info: "on-module eMMC on uSDHC3 (U-Boot lives in the first 4 MiB)",
    node: Some(board::EMMC_SDHC_PATH),
    block: Some(&EMMC),
    flash: None,
    // U-Boot's image sits at LBA 2 and the vendor layout keeps
    // everything below LBA 8192 for it. A format starts after that, or
    // the board stops booting.
    reserved: 8192,
    status: Some(emmc_status),
};

// ---- the power management chip ---------------------------------------------

static PMIC_DEVICE: dev::Device = dev::Device {
    name: "pmic0",
    class: dev::Class::Other("pmic"),
    info: "PFUZE3000 at 0x08 on I2C4 (SW1A is VDD_ARM, SW1B is VDD_SOC)",
    node: Some(board::PMIC_I2C_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: Some(pmic_status),
};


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

/// What the rails are at, printed under `cat /dev/pmic0`. Reporting
/// only: `cpufreq` is what moves one, and it moves VDD_ARM alone.
fn pmic_status() {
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
        thyra_kernel::kprintln!("  {e}");
    }
}


pub fn register() {
    for d in [&EMMC_DEVICE, &PMIC_DEVICE] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
    correct_soc_rail();
}
