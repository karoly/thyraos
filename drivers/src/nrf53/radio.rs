//! The 2.4 GHz RADIO on the nRF5340 network core, configured for BLE
//! 1 Mbit advertising. This is the bottom of the Bluetooth stack: it
//! puts legal BLE advertising PDUs on the three primary channels
//! (37/38/39). Connections and the higher layers build on top.
//!
//! Base addresses come from the board tree (RADIO and NET_CLOCK
//! nodes), not hardcoded here: the peripheral is the board's to place.
//! EasyDMA reads the PDU straight from RAM (no data cache on this
//! core, so no maintenance).
//!
//! BLE physical layer, all fixed by the spec, not choices:
//! access address 0x8E89BED6, CRC-24 poly 0x100065B init 0x555555,
//! data whitening seeded with the channel index, 8-bit preamble.

use core::ptr::{read_volatile, write_volatile};

use thyra_hal::dt::MmioNode;

// RADIO register offsets (from the peripheral base).
pub(crate) const TASKS_TXEN: usize = 0x000;
pub(crate) const TASKS_RXEN: usize = 0x004;
pub(crate) const TASKS_DISABLE: usize = 0x010;
pub(crate) const EVENTS_ADDRESS: usize = 0x104;
pub(crate) const EVENTS_END: usize = 0x10C;
pub(crate) const EVENTS_DISABLED: usize = 0x110;
pub(crate) const CRCSTATUS: usize = 0x400;
const STATE: usize = 0x550;
pub(crate) const PACKETPTR: usize = 0x504;
const FREQUENCY: usize = 0x508;
const TXPOWER: usize = 0x50C;
const MODE: usize = 0x510;
const PCNF0: usize = 0x514;
const PCNF1: usize = 0x518;
const BASE0: usize = 0x51C;
const PREFIX0: usize = 0x524;
const TXADDRESS: usize = 0x52C;
const RXADDRESSES: usize = 0x530;
const CRCCNF: usize = 0x534;
const CRCPOLY: usize = 0x538;
const CRCINIT: usize = 0x53C;
const TIFS: usize = 0x544;
pub(crate) const SHORTS: usize = 0x200;
const DATAWHITEIV: usize = 0x554;

// CLOCK register offsets.
const TASKS_HFCLKSTART: usize = 0x000;
const EVENTS_HFCLKSTARTED: usize = 0x100;

const MODE_BLE_1MBIT: u32 = 3;
pub(crate) const SHORT_READY_START: u32 = 1 << 0;
pub(crate) const SHORT_END_DISABLE: u32 = 1 << 1;
// Hardware inter-frame turnaround: DISABLED chains straight into the
// opposite ramp-up, and the TIFS register makes the radio hold START
// until exactly 150 us after the previous packet's last bit. That is
// what turns the 150 us Bluetooth turnaround from a software deadline
// into a register write.
pub(crate) const SHORT_DISABLED_TXEN: u32 = 1 << 2;
pub(crate) const SHORT_DISABLED_RXEN: u32 = 1 << 3;

/// The three BLE primary advertising channels and their frequency
/// offsets above 2400 MHz.
pub const ADV_CHANNELS: [(u8, u8); 3] = [(37, 2), (38, 26), (39, 80)];

/// GPIO as the NETWORK core sees it (its own peripheral aliases). The
/// application core assigns a pin to this core via PIN_CNF.MCUSEL
/// before we drive it.
const NET_P0: usize = 0x418C_0500;
const NET_P1: usize = 0x418C_0800;
const GPIO_OUTSET: usize = 0x008;
const GPIO_OUTCLR: usize = 0x00C;

/// The configured radio, bound to the board's RADIO/CLOCK bases, plus
/// the optional RF front-end enables this core keys: the power
/// amplifier around each transmit, the LNA around each receive.
pub struct Radio {
    base: usize,
    pa_base: usize,
    pa_mask: u32,
    lna_base: usize,
    lna_mask: u32,
}

impl Radio {
    pub(crate) fn w(&self, off: usize, val: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, val) };
    }
    pub(crate) fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    /// Read back the key config registers, for verifying the running
    /// setup without a debugger reset. Order: MODE, PCNF0, PCNF1,
    /// BASE0, PREFIX0, CRCPOLY, TXPOWER, POWER.
    pub fn dump_config(&self) -> [u32; 8] {
        [
            self.r(MODE),
            self.r(PCNF0),
            self.r(PCNF1),
            self.r(BASE0),
            self.r(PREFIX0),
            self.r(CRCPOLY),
            self.r(TXPOWER),
            self.r(0xFFC),
        ]
    }

    /// Bring up the radio: start HFXO for RF-grade timing and lock the
    /// BLE physical-layer configuration in. `pa_enable` is the front-end
    /// module's TX_EN pin, which this core keys around each packet: a
    /// power amplifier held on continuously draws far more than a
    /// battery-powered board can spare (it browns the supply out within
    /// seconds), so it must only be biased while actually transmitting.
    pub fn up(
        radio: &MmioNode,
        clock: &MmioNode,
        pa_enable: Option<thyra_hal::dt::PinRef>,
        lna_enable: Option<thyra_hal::dt::PinRef>,
    ) -> Radio {
        unsafe {
            write_volatile((clock.base + EVENTS_HFCLKSTARTED) as *mut u32, 0);
            write_volatile((clock.base + TASKS_HFCLKSTART) as *mut u32, 1);
            // Bounded: a dead crystal shows up as a radio that never
            // receives, not a boot that never finishes.
            for _ in 0..1_000_000 {
                if read_volatile((clock.base + EVENTS_HFCLKSTARTED) as *const u32) != 0 {
                    break;
                }
            }
        }
        let pin = |p: Option<thyra_hal::dt::PinRef>| match p {
            Some(p) => (if p.port == 0 { NET_P0 } else { NET_P1 }, 1u32 << p.pin),
            None => (0, 0),
        };
        let (pa_base, pa_mask) = pin(pa_enable);
        let (lna_base, lna_mask) = pin(lna_enable);
        let radio = Radio { base: radio.base, pa_base, pa_mask, lna_base, lna_mask };
        radio.w(MODE, MODE_BLE_1MBIT);
        radio.w(TXPOWER, 0); // 0 dBm

        // Packet shape: 1-byte S0 (PDU header), 8-bit LENGTH, no S1.
        radio.w(PCNF0, 8 | (1 << 8));
        // MAXLEN 37, base-address length 3 (+1 prefix = 4-byte AA),
        // little-endian, whitening on.
        radio.w(PCNF1, 37 | (3 << 16) | (1 << 25));

        // Advertising access address 0x8E89BED6 split into base+prefix.
        radio.w(BASE0, 0x89BE_D600);
        radio.w(PREFIX0, 0x0000_008E);
        radio.w(TXADDRESS, 0);
        radio.w(RXADDRESSES, 1);

        // CRC-24 over the PDU (skip the address), BLE poly and adv init.
        radio.w(CRCCNF, 3 | (1 << 8));
        radio.w(CRCPOLY, 0x0100_065B);
        radio.w(CRCINIT, 0x0055_5555);

        // Bluetooth's inter-frame spacing, enforced by hardware when a
        // DISABLED->TXEN/RXEN shortcut chains the turnaround.
        radio.w(TIFS, 150);

        // Ramp up straight into TX/RX, disable straight after the packet.
        radio.w(SHORTS, SHORT_READY_START | SHORT_END_DISABLE);
        radio
    }

    /// Point the radio at a connection's access address and CRC seed
    /// (from CONNECT_IND), or back at the fixed advertising ones.
    pub fn set_access(&self, aa: u32, crc_init: u32) {
        self.w(BASE0, aa << 8);
        self.w(PREFIX0, aa >> 24);
        self.w(CRCINIT, crc_init);
    }

    /// Tune to a channel index: frequency plus the whitening seed,
    /// which Bluetooth defines as that same index.
    pub fn set_channel(&self, ch: u8, freq: u8) {
        self.w(FREQUENCY, freq as u32);
        self.w(DATAWHITEIV, ch as u32);
    }

    /// Key the front-end's power amplifier on/off. No-op when the board
    /// has no FEM or has not handed us the pin.
    pub(crate) fn pa(&self, on: bool) {
        if self.pa_mask == 0 {
            return;
        }
        let off = if on { GPIO_OUTSET } else { GPIO_OUTCLR };
        unsafe { write_volatile((self.pa_base + off) as *mut u32, self.pa_mask) };
    }

    /// Key the front-end's receive LNA the same way. Cheap to run
    /// (a few mA) but still only biased while actually listening.
    pub(crate) fn lna(&self, on: bool) {
        if self.lna_mask == 0 {
            return;
        }
        let off = if on { GPIO_OUTSET } else { GPIO_OUTCLR };
        unsafe { write_volatile((self.lna_base + off) as *mut u32, self.lna_mask) };
    }

    fn tx_one(&self, pdu: &[u8], channel: u8, freq: u8) -> bool {
        self.w(FREQUENCY, freq as u32);
        self.w(DATAWHITEIV, channel as u32); // HW forces bit 6
        self.w(PACKETPTR, pdu.as_ptr() as u32);
        self.w(EVENTS_END, 0);
        self.w(EVENTS_DISABLED, 0);
        // PA on just for this packet: ramp-up is ~40 us, the packet
        // tens of microseconds, so the amplifier is biased well under
        // 1% of the time instead of continuously.
        self.pa(true);
        self.w(TASKS_TXEN, 1);
        let mut spins = 0u32;
        let mut ok = true;
        while self.r(EVENTS_DISABLED) == 0 {
            spins += 1;
            if spins > 1_000_000 {
                self.w(TASKS_DISABLE, 1);
                while self.r(EVENTS_DISABLED) == 0 {}
                ok = false; // ramp-up/transmit never completed
                break;
            }
        }
        self.pa(false);
        ok
    }

    /// Diagnostic: transmit once and report the peak RADIO STATE seen
    /// during the burst. States: 9 TXRU, 10 TXIDLE, 11 TX, 12 TXDISABLE.
    /// Reaching 11 proves the transmitter actually keyed (RF generated).
    pub fn tx_probe(&self, pdu: &[u8]) -> u32 {
        self.w(FREQUENCY, 2);
        self.w(DATAWHITEIV, 37);
        self.w(PACKETPTR, pdu.as_ptr() as u32);
        self.w(EVENTS_END, 0);
        self.w(EVENTS_DISABLED, 0);
        self.w(TASKS_TXEN, 1);
        let mut peak = 0u32;
        let mut spins = 0u32;
        while self.r(EVENTS_DISABLED) == 0 {
            let s = self.r(STATE);
            if s > peak {
                peak = s;
            }
            spins += 1;
            if spins > 2_000_000 {
                self.w(TASKS_DISABLE, 1);
                break;
            }
        }
        peak
    }

    /// Send an advertising PDU (header, length, payload) on all three
    /// primary channels. Returns how many channels actually completed
    /// a transmit (3 = healthy; fewer means the RADIO is not keying).
    pub fn advertise(&self, pdu: &[u8]) -> u32 {
        let mut done = 0;
        for (ch, freq) in ADV_CHANNELS {
            if self.tx_one(pdu, ch, freq) {
                done += 1;
            }
        }
        done
    }

    /// Listen on one channel for a single packet, up to `spin_limit`
    /// poll iterations. Some(true) = valid CRC, Some(false) = CRC
    /// error, None = timeout. Proves the PHY end to end against real
    /// BLE traffic.
    pub fn listen(&self, rx_buf: &mut [u8], channel: u8, freq: u8, spin_limit: u32) -> Option<bool> {
        self.w(FREQUENCY, freq as u32);
        self.w(DATAWHITEIV, channel as u32);
        self.w(PACKETPTR, rx_buf.as_ptr() as u32);
        self.w(EVENTS_END, 0);
        self.w(EVENTS_DISABLED, 0);
        self.lna(true);
        self.w(TASKS_RXEN, 1);
        let mut spins = 0u32;
        while self.r(EVENTS_DISABLED) == 0 {
            spins += 1;
            if spins > spin_limit {
                self.w(TASKS_DISABLE, 1);
                while self.r(EVENTS_DISABLED) == 0 {}
                self.lna(false);
                return None;
            }
        }
        self.lna(false);
        Some(self.r(CRCSTATUS) == 1)
    }
}
