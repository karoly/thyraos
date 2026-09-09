// What the Thingy:53 adds to the chip: the DC/DC supplies its
// inductors allow, the nRF21540 front-end module, the battery divider
// and gauge, and the on-board MX25R6435F serial NOR over a bit-banged
// SPI bus (the nRF5340's SPIM is EasyDMA-only, so a GPIO bus keeps
// this simple). Compiled into the board crate as `board::devices`;
// the chip image calls `early()` before it releases the network core
// and `register()` from its platform tasks.

use thyra_drivers::bitbang_spi::BitbangSpi;
use thyra_drivers::nrf53::gpio::{Input, Output, Pin, Pull};
use thyra_drivers::spinor::{self, BlockNor, SpiNor};
use thyra_hal::NoDevice;
use thyra_kernel::dev::{self, LazyBlock};
use thyra_kernel::kprintln;

/// Switch the main and radio supplies from their LDO reset default to
/// the on-board DC/DC converters (REGULATORS.VREGMAIN/VREGRADIO
/// DCDCEN): markedly better efficiency at radio-sized currents, and
/// what this board's stock firmware runs. The buck inductors are on
/// the board. (Once suspected of the standalone lockups; disproven,
/// see the idle comment, but kept for the efficiency.)
fn dcdc_enable() {
    const VREGMAIN_DCDCEN: usize = 0x5000_4704;
    const VREGRADIO_DCDCEN: usize = 0x5000_4904;
    unsafe {
        core::ptr::write_volatile(VREGMAIN_DCDCEN as *mut u32, 1);
        core::ptr::write_volatile(VREGRADIO_DCDCEN as *mut u32, 1);
    }
}

/// Set up the nRF21540 front-end module: select the on-board antenna
/// (ANT_SEL high) and default gain (MODE low). ANT_SEL is the one
/// that matters: with it low the transmit is routed to the terminated
/// port and nothing radiates, even though the RADIO is transmitting
/// and the receiver still hears nearby traffic by coupling (which
/// cost a long hunt to find). The FEM has no power-down GPIO here; it
/// is hardware enabled. The app core owns these two GPIOs and the
/// levels latch, so this runs once at boot.
fn fem_setup() {
    use thyra_drivers::nrf53::gpio::Pin;
    use thyra_hal::OutputPin;
    // Static, low-current mux settings stay with this core.
    let mut ant_sel = Pin::from_ref(board::FEM_ANT_SEL).into_output();
    let mut mode = Pin::from_ref(board::FEM_MODE).into_output();
    mode.set_low();
    ant_sel.set_high();

    // TX_EN and RX_EN belong to the radio, so hand both pins to the
    // network core (PIN_CNF.MCUSEL) and let it key the amplifier
    // around each transmit and the LNA around each receive window.
    // Holding the PA on continuously is what a battery-powered board
    // cannot afford; it must be pulsed.
    hand_pin_to_net(board::FEM_TX_EN);
    hand_pin_to_net(board::FEM_RX_EN);
}

/// Reassign one GPIO to the network core, configured as a driven
/// output with the input buffer off.
fn hand_pin_to_net(p: thyra_hal::dt::PinRef) {
    const P0_PIN_CNF: usize = 0x5084_2500 + 0x200;
    const P1_PIN_CNF: usize = 0x5084_2800 + 0x200;
    const DIR_OUTPUT: u32 = 1;
    const INPUT_DISCONNECT: u32 = 1 << 1;
    const MCUSEL_NETWORK: u32 = 1 << 28;
    let bank = if p.port == 0 { P0_PIN_CNF } else { P1_PIN_CNF };
    unsafe {
        core::ptr::write_volatile(
            (bank + 4 * p.pin as usize) as *mut u32,
            DIR_OUTPUT | INPUT_DISCONNECT | MCUSEL_NETWORK,
        );
    }
}

/// Battery gauge: sample BAT_MEAS (P0.06 = SAADC AIN2) through the
/// board's 1.5 M / 180 k divider, gated by BAT_MEAS_ENABLE (P0.16) so
/// the divider only drains the cell while measuring. The reading goes
/// to the network core as one mailbox word in the shared region
/// (tag | percent | millivolts); the GATT Battery Service serves it.
static BATTERY: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

/// Open-circuit voltage to remaining-charge map for a LiPo cell,
/// interpolated linearly between the points.
const BATT_CURVE: [(u32, u32); 8] = [
    (4180, 100),
    (4050, 90),
    (3950, 80),
    (3860, 60),
    (3790, 40),
    (3720, 20),
    (3600, 10),
    (3300, 0),
];

fn batt_percent(mv: u32) -> u32 {
    if mv >= BATT_CURVE[0].0 {
        return 100;
    }
    for w in BATT_CURVE.windows(2) {
        let ((hi_mv, hi_pct), (lo_mv, lo_pct)) = (w[0], w[1]);
        if mv >= lo_mv {
            return lo_pct + (hi_pct - lo_pct) * (mv - lo_mv) / (hi_mv - lo_mv);
        }
    }
    0
}

fn battery_gauge() {
    use thyra_drivers::nrf53::gpio::Pin;
    use thyra_drivers::nrf53::saadc::Saadc;
    use thyra_hal::OutputPin;
    const AIN_BAT_MEAS: u8 = 2; // P0.06
    let adc = Saadc::up(&board::SAADC);
    let mut enable = Pin::from_ref(board::BAT_MEAS_EN).into_output();
    let mailbox = (board::SHARED_SRAM.base + board::BATT_MAILBOX_OFF) as *mut u32;
    let mut logged = false;
    loop {
        enable.set_high();
        // Let the divider settle: it is megohm-class into the pin's
        // sampling network.
        thyra_kernel::sched::sleep_ms(5);
        let pin_mv = adc.sample_mv(AIN_BAT_MEAS);
        enable.set_low();
        // Divider: pin sees 180/(1500+180) of the cell.
        let batt_mv = pin_mv * 1680 / 180;
        let pct = batt_percent(batt_mv);
        unsafe {
            core::ptr::write_volatile(mailbox, 0xB1 << 24 | pct << 16 | (batt_mv & 0xFFFF));
        }
        if !logged {
            logged = true;
            thyra_kernel::kprintln!("battery: {batt_mv} mV, {pct}% (gauge running)");
        }
        thyra_kernel::sched::sleep_ms(10_000);
        thyra_kernel::kprintln!("battery: {batt_mv} mV, {pct}%");
    }
}

// Four lines to the flash: SCK/MOSI/MISO bit-banged (mode 0), CS a plain
// GPIO the driver frames. WP#/HOLD# (the chip's IO2/IO3) are board-tied,
// so the part stays in single-SPI mode.
type Bus = BitbangSpi<Output, Output, Input>;
type Nor = BlockNor<Bus, Output>;

/// The rewrite scratch, a static by [`spinor::Scratch`]'s rule.
static QSCRATCH: spinor::Scratch = spinor::Scratch::new();

fn qflash_up() -> Result<Nor, NoDevice> {
    let sck = Pin::from_ref(board::FLASH_SCK).into_output();
    let mosi = Pin::from_ref(board::FLASH_MOSI).into_output();
    let miso = Pin::from_ref(board::FLASH_MISO).into_input(Pull::Up);
    let bus = BitbangSpi::new(sck, mosi, miso);
    let cs = Pin::from_ref(board::FLASH_CS).into_output();
    let (nor, _id) = SpiNor::probe(bus, cs).ok_or(NoDevice)?;
    Ok(BlockNor::new(nor, &QSCRATCH))
}

static FLASH: LazyBlock<Nor, NoDevice> = LazyBlock::new(qflash_up);

static QFLASH_DEVICE: dev::Device = dev::Device {
    name: "flash0",
    class: dev::Class::Block,
    info: "8 MiB MX25R6435F NOR, bit-banged SPI (mode 0)",
    node: None,
    block: Some(&FLASH),
    flash: Some(&FLASH),
    reserved: 0,
    status: None,
};

thyra_cmd::command!("flashid", "JEDEC id of the on-board NOR flash", |_| {
    let r = FLASH.with(|f| {
        let id = f.nor().jedec_id();
        kprintln!(
            "jedec {:02x} {:02x} {:02x}: {} KiB{}",
            id[0],
            id[1],
            id[2],
            (1usize << id[2]) / 1024,
            if id == [0xC2, 0x28, 0x17] { " (Macronix MX25R6435F): PASS" } else { "" },
        );
        Ok(())
    });
    if r.is_err() {
        kprintln!("flash: no response (bus floats)");
    }
});

/// Before the network core is released: supplies, then the front-end
/// module, so the first advertisement reaches the air.
pub fn early() {
    dcdc_enable();
    fem_setup();
}

pub fn register() {
    if !dev::register(&QFLASH_DEVICE) {
        kprintln!("devreg: could not register {}", QFLASH_DEVICE.name);
    }
    BATTERY.spawn("battery", 4, battery_gauge).unwrap();
}
