//! The 2.4 GHz RADIO on the nRF5340 network core, configured for BLE
//! 1 Mbit advertising. This is the bottom of the Bluetooth stack: it
//! puts legal BLE advertising PDUs on the three primary channels
//! (37/38/39). Connections and the higher layers build on top.
//!
//! Register facts from the nRF5340 network-core product spec (SVD):
//! RADIO at 0x4100_8000, CLOCK at 0x4100_5000. EasyDMA reads the PDU
//! straight from RAM (no data cache on this core, so no maintenance).
//!
//! BLE physical layer, all fixed by the spec, not choices:
//! access address 0x8E89BED6, CRC-24 poly 0x100065B init 0x555555,
//! data whitening seeded with the channel index, 8-bit preamble.

use core::ptr::{read_volatile, write_volatile};

const RADIO: usize = 0x4100_8000;
const CLOCK: usize = 0x4100_5000;

// CLOCK: start the accurate high-frequency crystal for RF timing.
const TASKS_HFCLKSTART: usize = CLOCK + 0x000;
const EVENTS_HFCLKSTARTED: usize = CLOCK + 0x100;

// RADIO tasks/events.
const TASKS_TXEN: usize = RADIO + 0x000;
const TASKS_RXEN: usize = RADIO + 0x004;
const TASKS_DISABLE: usize = RADIO + 0x010;
const EVENTS_END: usize = RADIO + 0x10C;
const EVENTS_DISABLED: usize = RADIO + 0x110;
const CRCSTATUS: usize = RADIO + 0x400;

// RADIO configuration.
const PACKETPTR: usize = RADIO + 0x504;
const FREQUENCY: usize = RADIO + 0x508;
const TXPOWER: usize = RADIO + 0x50C;
const MODE: usize = RADIO + 0x510;
const PCNF0: usize = RADIO + 0x514;
const PCNF1: usize = RADIO + 0x518;
const BASE0: usize = RADIO + 0x51C;
const PREFIX0: usize = RADIO + 0x524;
const TXADDRESS: usize = RADIO + 0x52C;
const RXADDRESSES: usize = RADIO + 0x530;
const CRCCNF: usize = RADIO + 0x534;
const CRCPOLY: usize = RADIO + 0x538;
const CRCINIT: usize = RADIO + 0x53C;
const SHORTS: usize = RADIO + 0x200;
const DATAWHITEIV: usize = RADIO + 0x554;

const MODE_BLE_1MBIT: u32 = 3;
const SHORT_READY_START: u32 = 1 << 0;
const SHORT_END_DISABLE: u32 = 1 << 1;

/// The three BLE primary advertising channels and their frequency
/// offsets above 2400 MHz.
pub const ADV_CHANNELS: [(u8, u8); 3] = [(37, 2), (38, 26), (39, 80)];

/// One-time RF bring-up: start HFXO and lock the BLE physical-layer
/// configuration in. Idempotent enough to call once at boot.
pub fn init() {
    unsafe {
        write_volatile(EVENTS_HFCLKSTARTED as *mut u32, 0);
        write_volatile(TASKS_HFCLKSTART as *mut u32, 1);
        while read_volatile(EVENTS_HFCLKSTARTED as *const u32) == 0 {}

        write_volatile(MODE as *mut u32, MODE_BLE_1MBIT);
        write_volatile(TXPOWER as *mut u32, 0); // 0 dBm

        // Packet shape: 1-byte S0 (PDU header), 8-bit LENGTH, no S1.
        write_volatile(PCNF0 as *mut u32, 8 | (1 << 8));
        // MAXLEN 37, base-address length 3 (+1 prefix = 4-byte AA),
        // little-endian, whitening on.
        write_volatile(PCNF1 as *mut u32, 37 | (3 << 16) | (1 << 25));

        // Advertising access address 0x8E89BED6 split into base+prefix.
        write_volatile(BASE0 as *mut u32, 0x89BE_D600);
        write_volatile(PREFIX0 as *mut u32, 0x0000_008E);
        write_volatile(TXADDRESS as *mut u32, 0);
        write_volatile(RXADDRESSES as *mut u32, 1);

        // CRC-24 over the PDU (skip the address), BLE poly and adv init.
        write_volatile(CRCCNF as *mut u32, 3 | (1 << 8));
        write_volatile(CRCPOLY as *mut u32, 0x0100_065B);
        write_volatile(CRCINIT as *mut u32, 0x0055_5555);

        // Ramp up straight into TX, disable straight after the packet.
        write_volatile(SHORTS as *mut u32, SHORT_READY_START | SHORT_END_DISABLE);
    }
}

/// Transmit one already-framed advertising PDU (header, length, then
/// payload) on a single channel. Blocks until the radio is idle again;
/// a whole PDU at 1 Mbit is tens of microseconds.
fn tx_one(pdu: &[u8], channel: u8, freq: u8) {
    unsafe {
        write_volatile(FREQUENCY as *mut u32, freq as u32);
        write_volatile(DATAWHITEIV as *mut u32, channel as u32); // HW forces bit 6
        write_volatile(PACKETPTR as *mut u32, pdu.as_ptr() as u32);
        write_volatile(EVENTS_DISABLED as *mut u32, 0);
        write_volatile(TASKS_TXEN as *mut u32, 1);
        let mut spins = 0u32;
        while read_volatile(EVENTS_DISABLED as *const u32) == 0 {
            spins += 1;
            if spins > 1_000_000 {
                write_volatile(TASKS_DISABLE as *mut u32, 1);
                break;
            }
        }
    }
}

/// Send an advertising PDU on all three primary channels.
pub fn advertise(pdu: &[u8]) {
    for (ch, freq) in ADV_CHANNELS {
        tx_one(pdu, ch, freq);
    }
}

/// Listen on one channel for a single packet, up to `spin_limit` poll
/// iterations. Returns Some(true) if a packet arrived with a valid
/// CRC, Some(false) for a CRC error, None on timeout. Proves the PHY
/// configuration end to end against real BLE traffic in the air.
pub fn listen(rx_buf: &mut [u8], channel: u8, freq: u8, spin_limit: u32) -> Option<bool> {
    unsafe {
        write_volatile(FREQUENCY as *mut u32, freq as u32);
        write_volatile(DATAWHITEIV as *mut u32, channel as u32);
        write_volatile(PACKETPTR as *mut u32, rx_buf.as_ptr() as u32);
        write_volatile(EVENTS_END as *mut u32, 0);
        write_volatile(EVENTS_DISABLED as *mut u32, 0);
        write_volatile(TASKS_RXEN as *mut u32, 1);
        let mut spins = 0u32;
        while read_volatile(EVENTS_DISABLED as *const u32) == 0 {
            spins += 1;
            if spins > spin_limit {
                write_volatile(TASKS_DISABLE as *mut u32, 1);
                while read_volatile(EVENTS_DISABLED as *const u32) == 0 {}
                return None;
            }
        }
        Some(read_volatile(CRCSTATUS as *const u32) == 1)
    }
}
