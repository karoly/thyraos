//! The BCM43xx as one device: bring-up, scan, join, and the Ethernet
//! view the IP stack runs on.
//!
//! The chip needs fourteen things done in a fixed order with sleeps
//! between them before it will scan: power, host init, SDIO
//! enumeration, function 1, the ALP clock, block size, the core map,
//! the HT clock, NVRAM, firmware, the console, function 2, the event
//! mask, WLC_UP. That order and those sleeps used to be the board
//! image's business; here they are the module's, behind [`Wifi::up`].
//! The board keeps what is truly the board's: pad routing, the power
//! pin, the firmware bytes, and where its entropy comes from.
//!
//! One lock covers the WLAN handle and every buffer, so the shell's
//! `wifi` command and the IP stack's netd can drive the same SDIO
//! device under a preemptive kernel. A scan or a join holds it for
//! seconds; netd waits, which is fine (no traffic mid-join).

use core::fmt;

use thyra_hal::{EthDevice, SdHost};
use thyra_kernel::sync::Mutex;
use thyra_kernel::{kprintln, sched, timer};

use super::wlan::{
    escan_request, parse_escan_hit, Event, ScanHit, Wlan, WlanError, CH_EVENT, E_ESCAN_RESULT, WLC_UP,
};
use super::{build_nvram, Backplane};
use crate::sd::sdio;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WifiError {
    /// `up` has not run, or failed.
    NotUp,
    /// One step of bring-up or join failed, named.
    Step { step: &'static str, cause: WlanError },
    /// The scan produced this many hits, then went quiet past its deadline.
    ScanTimeout(u32),
    /// The 4-way handshake did not complete.
    Handshake(WlanError),
}

impl fmt::Display for WifiError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            WifiError::NotUp => write!(f, "not up yet, run 'wifi' first"),
            WifiError::Step { step, cause } => write!(f, "{step} failed: {cause:?}"),
            WifiError::ScanTimeout(n) => write!(f, "scan timed out after {n} networks"),
            WifiError::Handshake(e) => write!(f, "handshake failed: {e:?}"),
        }
    }
}

fn at<T, E: Into<WlanError>>(step: &'static str, r: Result<T, E>) -> Result<T, WifiError> {
    r.map_err(|e| WifiError::Step { step, cause: e.into() })
}

/// What the module reports about itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Status {
    pub up: bool,
    pub joined: bool,
    pub mac: [u8; 6],
}

/// Every buffer the protocol needs, owned here so nothing 4 KiB ever
/// sits on a task stack: CMD53 staging, the processed NVRAM blob, one
/// frame, and the data path's TX and RX staging.
struct Bufs {
    scratch: [u8; 512],
    nvram: [u8; 4096],
    frames: [u8; 4096],
    tx: [u8; 2048],
    rx: [u8; 2048],
}

struct State<H: SdHost + 'static> {
    wl: Option<Wlan<'static, H>>,
    mac: Option<[u8; 6]>,
    bufs: Bufs,
}

pub struct Wifi<H: SdHost + 'static> {
    host: &'static H,
    /// Route pads and clocks; runs once, before the first power-up.
    prepare: fn(),
    /// Drive WL_REG_ON.
    power: fn(bool),
    fw: &'static [u8],
    nvram_txt: &'static [u8],
    state: Mutex<State<H>>,
}

impl<H: SdHost + Sync + 'static> Wifi<H> {
    pub const fn new(
        host: &'static H,
        prepare: fn(),
        power: fn(bool),
        fw: &'static [u8],
        nvram_txt: &'static [u8],
    ) -> Self {
        Self {
            host,
            prepare,
            power,
            fw,
            nvram_txt,
            state: Mutex::new(State {
                wl: None,
                mac: None,
                bufs: Bufs {
                    scratch: [0; 512],
                    nvram: [0; 4096],
                    frames: [0; 4096],
                    tx: [0; 2048],
                    rx: [0; 2048],
                },
            }),
        }
    }

    pub fn status(&self) -> Status {
        let s = self.state.lock();
        Status { up: s.wl.is_some(), joined: s.mac.is_some(), mac: s.mac.unwrap_or([0; 6]) }
    }

    /// Bring the chip to "interface up": power, enumerate, load the
    /// firmware, open the protocol channel. A no-op once done.
    pub fn up(&self) -> Result<(), WifiError> {
        let mut s = self.state.lock();
        if s.wl.is_some() {
            return Ok(());
        }
        let State { wl: slot, bufs, .. } = &mut *s;

        (self.prepare)();
        // Power cycle the module: REG_ON low, then high, then let the
        // chip's internal power-up finish (the datasheet asks for ms,
        // the vendor driver waits far longer; be generous).
        (self.power)(false);
        sched::sleep_ms(10);
        (self.power)(true);
        sched::sleep_ms(150);

        at("host init", self.host.reset().map_err(sdio::from_host))?;
        let card = at("enumeration", sdio::enumerate(self.host))?;
        kprintln!(
            "wifi: SDIO card up: {:04x}:{:04x} (ocr {:#010x}, {} functions, rca {:#06x}, cccr rev {:#04x})",
            card.vendor, card.device, card.ocr, card.functions, card.rca, card.cccr_rev,
        );

        // Through function 1 onto the chip's backplane.
        let bp = Backplane::new(self.host);
        at("full-speed switch", bp.full_speed())?;
        at("F1 enable", bp.enable_f1())?;
        at("ALP clock", bp.request_alp())?;
        at("F1 block size", bp.set_block_size(1, 64))?;
        let (id, rev) = at("backplane read", bp.chip_id())?;
        kprintln!("wifi: backplane up: chip {id:#06x} rev {rev}");

        // Firmware and NVRAM into chip RAM, then let it boot.
        let cores = at("EROM walk", bp.discover_cores())?;
        kprintln!(
            "wifi: cores: cc {:#010x} sdiod {:#010x} arm {:#010x}/{:#010x} d11 {:#010x}",
            cores.chipcommon, cores.sdiod, cores.arm, cores.arm_wrap, cores.d11,
        );
        if bp.request_ht().is_err() {
            // Not fatal: the download also runs on the ALP clock, just slower.
            kprintln!("wifi: HT clock not granted, downloading on ALP");
        }
        let nvlen = build_nvram(self.nvram_txt, &mut bufs.nvram);
        kprintln!("wifi: downloading {} bytes firmware + {nvlen} bytes nvram", self.fw.len());
        at("firmware start", bp.start_firmware(&cores, self.fw, &bufs.nvram[..nvlen], &mut bufs.scratch))?;
        // Give the CR4 time to boot and publish its shared area.
        sched::sleep_ms(250);
        let caddr = at("shared area", bp.console_addr())?;
        let n = at("console read", bp.read_console(caddr, &mut bufs.frames))?;
        print_fw_console(&bufs.frames[..n]);
        kprintln!("wifi: firmware is up ({n} console bytes)");

        // Open function 2 and speak BCDC to the firmware.
        let mut wl = Wlan::new(bp, &cores);
        at("F2 bring-up", wl.f2_up())?;
        let frames = &mut bufs.frames;
        // Subscribe to the events the scan and join paths read. GET the
        // firmware's mask (its length is the firmware's truth: 16 bytes
        // is BUFTOOSHORT for this one), OR our bits in, SET the same length.
        let mut mask = [0u8; 64];
        let mask_len = match wl.iovar_get("event_msgs", 64, frames, |_| {}) {
            Ok(n) if n > 0 && n <= 64 => {
                mask[..n].copy_from_slice(&frames[..n]);
                n
            }
            _ => 24,
        };
        for bit in [0u32, 3, 7, 11, 16, 46, 69] {
            mask[(bit / 8) as usize] |= 1 << (bit % 8);
        }
        if let Err(e) = wl.iovar_set("event_msgs", &mask[..mask_len], frames, |_| {}) {
            let mut head = [0u8; 16];
            let (ints, seq, max) = wl.debug_snapshot(&mut head);
            kprintln!("wifi: intstatus {ints:#010x} tx_seq {seq} tx_max {max} f2 head {head:02x?}");
            dump_fw_console(wl.backplane(), frames);
            return Err(WifiError::Step { step: "event mask", cause: e });
        }
        // The firmware's minimum-power-consumption logic downs the WLAN
        // core whenever it is idle and unassociated, which also blocks
        // active scanning; hold it up while we are the ones driving.
        if let Err(e) = wl.iovar_set("mpc", &0u32.to_le_bytes(), frames, |_| {}) {
            kprintln!("wifi: mpc=0 failed: {e:?} (continuing)");
        }
        if let Err(e) = wl.ioctl(true, WLC_UP, &[], frames, |_| {}) {
            dump_fw_console(wl.backplane(), frames);
            return Err(WifiError::Step { step: "WLC_UP", cause: e });
        }
        *slot = Some(wl);
        Ok(())
    }

    /// Broadcast scan: fire an escan and hand each new BSS to `on_hit`
    /// as its event lands (the firmware repeats an AP once per beacon;
    /// duplicates are dropped here). Returns how many, or how many it
    /// had found when the 15 s deadline passed.
    pub fn scan(&self, mut on_hit: impl FnMut(&ScanHit)) -> Result<u32, WifiError> {
        let mut s = self.state.lock();
        let State { wl, bufs, .. } = &mut *s;
        let wl = wl.as_mut().ok_or(WifiError::NotUp)?;
        let frames = &mut bufs.frames;

        let mut req = [0u8; 80];
        let n = escan_request(0x53ca, &mut req);
        at("escan start", wl.iovar_set("escan", &req[..n], frames, |_| {}))?;
        let deadline = timer::ticks().wrapping_add(1500);
        let mut hits = 0u32;
        let mut seen = [[0u8; 6]; 64];
        let mut nseen = 0usize;
        while !timer::deadline_passed(deadline) {
            let frame = match at("scan poll", wl.poll_frame(frames))? {
                None => {
                    sched::sleep(1);
                    continue;
                }
                Some(f) => f,
            };
            if frame.channel != CH_EVENT {
                continue;
            }
            let Some(ev) = Event::parse(&frames[frame.start..frame.end]) else { continue };
            if ev.event_type != E_ESCAN_RESULT {
                continue;
            }
            if ev.status != 8 {
                return Ok(hits); // complete
            }
            let d = frame.start + ev.data_start;
            if let Some(hit) = parse_escan_hit(&frames[d..d + ev.data_len]) {
                if seen[..nseen].contains(&hit.bssid) {
                    continue;
                }
                if nseen < seen.len() {
                    seen[nseen] = hit.bssid;
                    nseen += 1;
                }
                hits += 1;
                on_hit(&hit);
            }
        }
        Err(WifiError::ScanTimeout(hits))
    }

    /// Associate with a WPA2-PSK network and run the 4-way handshake
    /// on the host; the firmware does CCMP afterwards. `pmk` is the
    /// passphrase and SSID already stretched, `snonce` 32 fresh random
    /// bytes. Returns the interface's MAC once keys are installed.
    pub fn join(&self, ssid: &str, pmk: [u8; 32], snonce: [u8; 32]) -> Result<[u8; 6], WifiError> {
        let mut s = self.state.lock();
        let State { wl, mac: joined, bufs } = &mut *s;
        let wl = wl.as_mut().ok_or(WifiError::NotUp)?;
        let Bufs { scratch, frames, .. } = bufs;
        // A previous attempt may have left its frames behind; start clean.
        let stale = wl.drain(frames);
        if stale > 0 {
            kprintln!("wifi: dropped {stale} stale frame(s) before joining");
        }
        wl.join_wpa2(ssid.as_bytes(), scratch)
            .map_err(|(step, cause)| WifiError::Step { step, cause })?;
        kprintln!("wifi: associating with '{ssid}', running host handshake...");
        wl.wpa2_handshake(pmk, snonce, frames, scratch).map_err(WifiError::Handshake)?;
        let mac = at("cur_etheraddr", wl.mac(scratch))?;
        *joined = Some(mac);
        Ok(mac)
    }

    /// The data path as an Ethernet device, for the IP stack.
    pub fn eth(&'static self) -> WifiEth {
        WifiEth(self)
    }
}

/// What the IP stack and the shell need from a WiFi module, host type
/// erased: the platform attaches one of these without naming the host.
pub trait WifiDevice: Sync {
    fn status(&self) -> Status;
    fn eth_send(&self, frame: &[u8]) -> bool;
    fn eth_recv(&self, out: &mut [u8]) -> Option<usize>;
}

impl<H: SdHost + Sync + 'static> WifiDevice for Wifi<H> {
    fn status(&self) -> Status {
        Wifi::status(self)
    }

    fn eth_send(&self, frame: &[u8]) -> bool {
        let mut s = self.state.lock();
        let State { wl, bufs, .. } = &mut *s;
        match wl.as_mut() {
            Some(wl) => wl.data_send(frame, &mut bufs.tx).unwrap_or(false),
            None => false,
        }
    }

    fn eth_recv(&self, out: &mut [u8]) -> Option<usize> {
        let mut s = self.state.lock();
        let State { wl, bufs, .. } = &mut *s;
        let wl = wl.as_mut()?;
        loop {
            let n = wl.data_recv(out, &mut bufs.rx, |_| {}).ok().flatten()?;
            if n >= 14 && out[12] == 0x88 && out[13] == 0x8e {
                continue;
            }
            return Some(n);
        }
    }
}

/// The firmware logs protocol complaints to an in-RAM console; print
/// whatever it wrote since boot.
fn dump_fw_console<H: SdHost>(bp: &Backplane<H>, buf: &mut [u8]) {
    let Ok(addr) = bp.console_addr() else { return };
    let Ok(n) = bp.read_console(addr, buf) else { return };
    print_fw_console(&buf[..n]);
}

fn print_fw_console(text: &[u8]) {
    for line in text.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        if let Ok(s) = core::str::from_utf8(line) {
            kprintln!("wl: {}", s.trim_end());
        }
    }
}

/// Plaintext 802.3 frames over the data channel; the firmware
/// encrypts and decrypts with the installed keys. EAPOL frames
/// (rekeying, not handled yet) are skipped, not delivered as IP.
pub struct WifiEth(pub &'static dyn WifiDevice);

impl EthDevice for WifiEth {
    fn send(&mut self, frame: &[u8]) -> bool {
        self.0.eth_send(frame)
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        self.0.eth_recv(out)
    }
}
