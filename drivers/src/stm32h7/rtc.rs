//! RTC: the backup-domain calendar, clocked from the 32.768 kHz LSE
//! crystal when it starts, from LSI when it doesn't (reported, not
//! assumed; the wait is bounded). Because the block sits in the backup
//! domain, a running calendar survives resets and reflashes; `init` is
//! deliberately idempotent so the proof "time kept ticking across a
//! reflash" falls out of normal use.

use core::ptr::{read_volatile, write_volatile};

use super::rcc;

const RTC: usize = 0x5800_4000;
const TR: usize = RTC + 0x00;
const DR: usize = RTC + 0x04;
const ISR: usize = RTC + 0x0C;
const PRER: usize = RTC + 0x10;
const WPR: usize = RTC + 0x24;

const PWR_CR1: usize = 0x5802_4800;
const CR1_DBP: u32 = 1 << 8;

const ISR_INIT: u32 = 1 << 7;
const ISR_INITF: u32 = 1 << 6;
const ISR_RSF: u32 = 1 << 5;

const BDCR_LSEON: u32 = 1 << 0;
const BDCR_LSERDY: u32 = 1 << 1;
const BDCR_RTCSEL_MASK: u32 = 0b11 << 8;
const BDCR_RTCSEL_LSE: u32 = 0b01 << 8;
const BDCR_RTCSEL_LSI: u32 = 0b10 << 8;
const BDCR_RTCEN: u32 = 1 << 15;
const BDCR_BDRST: u32 = 1 << 16;

const CSR_LSION: u32 = 1 << 0;
const CSR_LSIRDY: u32 = 1 << 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Lse,
    Lsi,
}

fn reg(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn set(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// Bring the calendar up. Returns the clock source and whether the
/// calendar was already running (= time survived the last reset);
/// `None` if neither oscillator came up.
pub fn init() -> Option<(Source, bool)> {
    rcc::enable(rcc::APB4ENR, 16); // RTCAPBEN: register-interface clock
    set(PWR_CR1, reg(PWR_CR1) | CR1_DBP); // unlock the backup domain

    // Already configured? RTCEN and RTCSEL live in the backup domain and
    // only BDRST clears them, so this survives resets and reflashes.
    // (Deliberately NOT the INITS flag: hardware sets that only once the
    // year field is non-zero, so a calendar ticking since 2000-01-01
    // would read as "uninitialized" and be wiped here. Found on silicon.)
    let bdcr = reg(rcc::BDCR);
    if bdcr & BDCR_RTCEN != 0 && bdcr & BDCR_RTCSEL_MASK != 0 {
        let src = if bdcr & BDCR_RTCSEL_MASK == BDCR_RTCSEL_LSE { Source::Lse } else { Source::Lsi };
        return Some((src, true));
    }

    // Fresh bring-up. RTCSEL is write-once per backup-domain reset, so
    // clear the domain first to be free to choose.
    set(rcc::BDCR, BDCR_BDRST);
    set(rcc::BDCR, 0);

    // LSE first; crystals start slowly, so the bounded wait is generous.
    set(rcc::BDCR, BDCR_LSEON);
    let mut source = Source::Lsi;
    for _ in 0..150 {
        if reg(rcc::BDCR) & BDCR_LSERDY != 0 {
            source = Source::Lse;
            break;
        }
        thyra_kernel::sched::sleep_ms(20);
    }
    let (sel, sync_div) = match source {
        Source::Lse => (BDCR_RTCSEL_LSE, 255), // 32768 / 128 / 256 = 1 Hz
        Source::Lsi => {
            set(rcc::BDCR, 0); // give up on LSE
            set(rcc::CSR, reg(rcc::CSR) | CSR_LSION);
            let mut up = false;
            for _ in 0..1_000_000 {
                if reg(rcc::CSR) & CSR_LSIRDY != 0 {
                    up = true;
                    break;
                }
            }
            if !up {
                return None;
            }
            (BDCR_RTCSEL_LSI, 249) // ~32000 / 128 / 250 = 1 Hz
        }
    };
    set(rcc::BDCR, reg(rcc::BDCR) | sel | BDCR_RTCEN);

    // Calendar init: unlock, stop, set prescalers, start at 00:00:00
    // (the reset date, 2000-01-01, stands until someone sets it).
    unlock();
    set(ISR, reg(ISR) | ISR_INIT);
    if !wait_isr(ISR_INITF) {
        lock();
        return None;
    }
    set(PRER, sync_div); // sync first, then the joint write (RM order)
    set(PRER, (127 << 16) | sync_div);
    set(TR, 0);
    set(ISR, reg(ISR) & !ISR_INIT);
    lock();
    Some((source, false))
}

/// (hours, minutes, seconds, year, month, day), read coherently through
/// the shadow registers.
pub fn now() -> (u8, u8, u8, u16, u8, u8) {
    unlock();
    set(ISR, reg(ISR) & !ISR_RSF);
    lock();
    wait_isr(ISR_RSF);
    let tr = reg(TR);
    let dr = reg(DR); // TR locks DR until DR is read; this order matters
    (
        from_bcd((tr >> 16) & 0x3F),
        from_bcd((tr >> 8) & 0x7F),
        from_bcd(tr & 0x7F),
        2000 + from_bcd((dr >> 16) & 0xFF) as u16,
        from_bcd((dr >> 8) & 0x1F),
        from_bcd(dr & 0x3F),
    )
}

/// Set the time of day (24 h); the date stays.
pub fn set_hms(h: u8, m: u8, s: u8) -> bool {
    unlock();
    set(ISR, reg(ISR) | ISR_INIT);
    if !wait_isr(ISR_INITF) {
        lock();
        return false;
    }
    set(TR, (to_bcd(h) << 16) | (to_bcd(m) << 8) | to_bcd(s));
    set(ISR, reg(ISR) & !ISR_INIT);
    lock();
    true
}

/// Set the date (the weekday field is left at Monday; nothing here
/// consumes it).
pub fn set_ymd(year: u16, month: u8, day: u8) -> bool {
    unlock();
    set(ISR, reg(ISR) | ISR_INIT);
    if !wait_isr(ISR_INITF) {
        lock();
        return false;
    }
    let y = (year.saturating_sub(2000) % 100) as u32;
    set(DR, (to_bcd(y as u8) << 16) | (1 << 13) | (to_bcd(month) << 8) | to_bcd(day));
    set(ISR, reg(ISR) & !ISR_INIT);
    lock();
    true
}

/// The subsecond counter and its tick rate in Hz: a timebase clocked
/// by the 32.768 kHz crystal (or LSI), which makes it the reference
/// for measuring clocks the CPU itself is derived from. `None` until
/// the RTC runs. The rate comes from PRER and the selected source, not
/// from assumptions about who configured them.
pub fn subsecond_ref() -> Option<(u32, u32)> {
    let bdcr = reg(rcc::BDCR);
    if bdcr & BDCR_RTCEN == 0 {
        return None;
    }
    let src_hz = if bdcr & BDCR_RTCSEL_MASK == BDCR_RTCSEL_LSE { 32_768 } else { 32_000 };
    let prediv_a = (reg(PRER) >> 16) & 0x7F;
    let ssr = reg(RTC + 0x28); // SSR
    let _ = reg(DR); // reading SSR locks the shadow set; DR unlocks it
    Some((ssr, src_hz / (prediv_a + 1)))
}

fn unlock() {
    set(WPR, 0xCA);
    set(WPR, 0x53);
}

fn lock() {
    set(WPR, 0xFF);
}

fn wait_isr(mask: u32) -> bool {
    for _ in 0..1_000_000 {
        if reg(ISR) & mask != 0 {
            return true;
        }
    }
    false
}

fn to_bcd(v: u8) -> u32 {
    ((v as u32 / 10) << 4) | (v as u32 % 10)
}

fn from_bcd(v: u32) -> u8 {
    (((v >> 4) * 10) + (v & 0xF)) as u8
}
