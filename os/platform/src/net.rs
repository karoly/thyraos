//! The [`thyra_net`] IPv4 stack on whatever link a board has: the
//! shell commands (`net`, `ntp`, `http`, `speedtest`) and the `netd`
//! background task that keeps the board answering ARP and ping between
//! commands and renews the DHCP lease at half-life. Everything except
//! the [`link`] adapter is board-independent. Three adapters exist:
//! the DISCO (EQOS MAC, MII) and the XMC4700 Relax Kit (the older
//! Synopsys MAC, RMII) share the wired one, which negotiates a PHY
//! over MDIO through per-board [`glue`]; the Pico-Pi's BCM43xx WiFi
//! module is the third, attached by the image once it is joined.
//!
//! Ownership: `NET` is one mutex over the whole interface. Commands
//! hold it for their entire exchange; `netd` takes it in short sips.
//! A command that waits seconds therefore also answers pings (its own
//! polling does that), and `netd` covers the quiet stretches.
//!
//! History: bringing this stack up once "wedged the M4" on the H745.
//! The real mechanism was nothing in here: routing PA1 as ETH_RX_CLK
//! fed a 25 MHz clock into EXTI line 1, which doubled as the M4's
//! doorbell interrupt, and the storm starved that core. The doorbells
//! live on HSEM notifications now (see the platform mains).

use thyra_kernel::prelude::*;
use thyra_kernel::sync::Mutex;

use thyra_net::{fmt_ip, DhcpEvent, Netif, Pkt, TcpEnd, Ip};

/// What differs per board: pad routing, the MDIO bus and MAC device
/// types, and whether an RTC is wired. The MAC address is not in here:
/// it is derived from the machine's identity, which the kernel keeps
/// and the board registers a source for.
#[cfg(feature = "eth-stm32h7")]
mod glue {
    use board_current as board;
    use thyra_drivers::stm32h7::{eth, gpio, rtc};

    pub use eth::RAM_CLAIM;
    pub type Dev = eth::Eth;

    /// Route the pads once and power the MAC's bus clocks; returns
    /// the station-management bus.
    pub fn mdio_up() -> eth::Mdio {
        use core::sync::atomic::{AtomicBool, Ordering};
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            for p in board::ETH_MII_PINS {
                let pin = gpio::Pin::from_ref(p);
                pin.very_high_speed(); // 25 MHz MII edges
                pin.into_alternate(p.af);
            }
            for p in [board::ETH_MDIO, board::ETH_MDC] {
                gpio::Pin::from_ref(p).into_alternate(p.af);
            }
        }
        eth::mdio()
    }

    pub fn dev_up(mac: &[u8; 6], speed100: bool, full_duplex: bool) -> Option<Dev> {
        eth::up(&board::ETH_SRAM, mac, speed100, full_duplex)
    }

    /// The H7's RTC is driven: set it, report success.
    pub fn rtc_set(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> Option<bool> {
        Some(rtc::init().is_some() && rtc::set_ymd(y, mo, d) && rtc::set_hms(h, mi, s))
    }
}

#[cfg(feature = "eth-xmc4")]
mod glue {
    use board_current as board;
    use thyra_drivers::xmc4::{eth, gpio};

    pub use eth::RAM_CLAIM;
    pub type Dev = eth::Eth;

    /// Route the ETH0_CON input muxes and the pads (port control
    /// before module enable, the vendor's order), then ungate the
    /// MAC. RX pads are plain inputs (two of them on the analog port
    /// P15, where `into_input` also lifts PDISC); TX pads get the
    /// strong-medium pad class the 50 MHz RMII timing needs; MDIO is
    /// the MAC's own via hardware control (HW0).
    pub fn mdio_up() -> eth::Mdio {
        use core::sync::atomic::{AtomicBool, Ordering};
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            eth::rmii_route(&eth::RmiiSources {
                rxd0: board::ETH_RXD0_SOURCE,
                rxd1: board::ETH_RXD1_SOURCE,
                rxer: board::ETH_RXER_SOURCE,
                clk_rmii: board::ETH_CLK_RMII_SOURCE,
                crs_dv: board::ETH_CRS_DV_SOURCE,
                mdio: board::ETH_MDIO_SOURCE,
            });
            for p in board::ETH_RX_PINS {
                gpio::Pin::from_ref(p).into_input(false);
            }
            for p in board::ETH_TX_PINS.iter().chain(&[board::ETH_MDC]) {
                let pin = gpio::Pin::from_ref(*p);
                pin.output_strength(1); // strong, medium edge
                pin.set_mode(gpio::Mode::Alt(p.af));
            }
            let mdio = gpio::Pin::from_ref(board::ETH_MDIO);
            mdio.output_strength(0); // strong, sharp edge
            mdio.hardware_control();
        }
        // The MDC divider wants the real clock; the calibration task
        // publishes it a couple of seconds after boot. Until then
        // assume the PLL target: at either true rate that choice
        // keeps MDC inside the IEEE ceiling.
        let hz = match thyra_kernel::measure_cpu_hz() {
            0 => 144_000_000,
            h => h,
        };
        eth::Mdio::new(hz)
    }

    pub fn dev_up(mac: &[u8; 6], speed100: bool, full_duplex: bool) -> Option<Dev> {
        eth::Eth::up(&board::ETH_SRAM, mac, speed100, full_duplex)
    }

    /// The XMC's calendar lives in the hibernate domain and needs no
    /// crystal, so `ntp` can set it like any other board's.
    pub fn rtc_set(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> Option<bool> {
        use thyra_drivers::xmc4::rtc;
        Some(rtc::init().is_some() && rtc::set_ymd(y, mo, d) && rtc::set_hms(h, mi, s))
    }
}

#[cfg(feature = "eth-mcxn")]
mod glue {
    use board_current as board;
    use thyra_drivers::mcxn::{eth, port, rtc};

    pub use eth::RAM_CLAIM;
    pub type Dev = eth::Eth;

    /// Route the nine RMII pads, then clock the MAC and pulse its
    /// reset. Every pin is function 9 on port 1 and needs no pull:
    /// the reference clock is an input the PHY drives, and the rest
    /// are the MAC's own signals.
    pub fn mdio_up() -> eth::Mdio {
        use core::sync::atomic::{AtomicBool, Ordering};
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            for p in [
                board::ETH_MDIO,
                board::ETH_MDC,
                board::ETH_TX_CLK,
                board::ETH_TXEN,
                board::ETH_TXD0,
                board::ETH_TXD1,
                board::ETH_RXDV,
                board::ETH_RXD0,
                board::ETH_RXD1,
            ] {
                port::function(p.port, p.pin, p.af);
            }
        }
        eth::mdio()
    }

    pub fn dev_up(mac: &[u8; 6], speed100: bool, full_duplex: bool) -> Option<Dev> {
        eth::up(&board::ETH_SRAM, mac, speed100, full_duplex)
    }

    /// The calendar is the IRTC in the VBAT domain, so `ntp` can set
    /// it like any other board's.
    pub fn rtc_set(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> Option<bool> {
        rtc::init();
        Some(rtc::set_now(rtc::unix(y, mo, d, h, mi, s)))
    }
}

/// The layer below the IP stack, whatever carries frames on this
/// board. An adapter says how its link comes up, where the frame
/// scratch and netd's stack live, and what it cannot do.
#[cfg(any(feature = "eth-stm32h7", feature = "eth-xmc4", feature = "eth-mcxn"))]
mod link {
    use super::glue;
    use board_current as board;
    use thyra_drivers::phy;
    use thyra_kernel::sched;

    pub type Dev = glue::Dev;
    pub use glue::rtc_set;

    /// Layout within the board tree's ETH_SRAM region: the driver
    /// claims its first bytes (`RAM_CLAIM`, 32 KiB on both MACs) for
    /// DMA rings and buffers, the platform takes the rest. Nothing
    /// here may live in .bss: on the H745 the M7's DTCM is nearly full
    /// and its last bytes are the boot/interrupt stack; 2.3 KiB of new
    /// statics once left it 512 bytes and the board fault-looped at
    /// the first tick (the linker now asserts 2 KiB headroom).
    ///
    ///   +0x8000  RX frame scratch (1600 B)
    ///   +0x8700  TX frame scratch (1600 B)
    ///   +0xA000  netd task stack  (8 KiB)
    const RX_SCRATCH: usize = board::ETH_SRAM.base + 0x8000;
    const TX_SCRATCH: usize = board::ETH_SRAM.base + 0x8700;
    const NETD_STACK_OFF: usize = 0xA000;
    const NETD_STACK_LEN: usize = 8192;

    // The platform carve-out starts where the driver's claim ends: if
    // a future RX_COUNT/BUF_LEN bump grows the driver's DMA region
    // past 0x8000, these scratch buffers would silently overlap live
    // DMA memory. Pin it at compile time instead of by comment agreement.
    const _: () = assert!(
        RX_SCRATCH - board::ETH_SRAM.base >= glue::RAM_CLAIM,
        "ETH_SRAM: platform scratch overlaps the driver's DMA claim"
    );
    const _: () = assert!(
        board::ETH_SRAM.base + NETD_STACK_OFF + NETD_STACK_LEN
            <= board::ETH_SRAM.base + board::ETH_SRAM.len,
        "ETH_SRAM: netd stack runs past the region"
    );

    /// Which link to bring up. This board has one, so the choice is
    /// only ever the obvious one; the type exists so that a board with
    /// two and a board with one are asked the same question.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Want {
        Either,
        Wired,
    }

    /// PHY link negotiated, MAC and DMA up. Returns the device and its
    /// station address, or the error text for the shell.
    pub fn up(_want: Want) -> Result<(Dev, [u8; 6]), &'static str> {
        let mut mdio = glue::mdio_up();
        let addr = phy::find(&mut mdio, board::ETH_PHY_ADDR).ok_or("no PHY on MDIO")?;
        let mut bmsr = 0;
        for _ in 0..40 {
            bmsr = phy::bmsr(&mut mdio, addr);
            if bmsr & phy::BMSR_ANEG_DONE != 0 && bmsr & phy::BMSR_LINK != 0 {
                break;
            }
            sched::sleep_ms(100);
        }
        if bmsr & phy::BMSR_LINK == 0 {
            return Err("no link (cable?)");
        }
        let (speed100, full_duplex) = phy::negotiated(&mut mdio, addr);
        let (mac, _) = thyra_kernel::machine::mac_address();
        let dev = glue::dev_up(&mac, speed100, full_duplex).ok_or("MAC DMA reset stuck")?;
        Ok((dev, mac))
    }

    /// What the wire is doing, printed under `cat /dev/eth0`. The PHY
    /// is asked rather than a cached flag read: a cable pulled after
    /// the link came up is exactly the case worth reporting.
    pub fn status() {
        let mut mdio = glue::mdio_up();
        let Some(addr) = phy::find(&mut mdio, board::ETH_PHY_ADDR) else {
            return thyra_kernel::kprintln!("  no PHY answers on the management bus");
        };
        let (id1, id2) = phy::id(&mut mdio, addr);
        thyra_kernel::kprintln!(
            "  PHY at {addr}: id {id1:04x}:{id2:04x}{}",
            phy::known_name(id1, id2)
        );
        // Twice: the link bit latches low across a drop, so one read
        // reports "it went down at some point" and two report now.
        let _ = phy::bmsr(&mut mdio, addr);
        let bmsr = phy::bmsr(&mut mdio, addr);
        if bmsr & phy::BMSR_LINK == 0 {
            return thyra_kernel::kprintln!("  link down (cable?)");
        }
        let (speed100, full) = phy::negotiated(&mut mdio, addr);
        thyra_kernel::kprintln!(
            "  link up, {} Mbit {} duplex{}",
            if speed100 { "100" } else { "10" },
            if full { "full" } else { "half" },
            if bmsr & phy::BMSR_ANEG_DONE != 0 { ", negotiated" } else { "" }
        );
        let (m, source) = thyra_kernel::machine::mac_address();
        thyra_kernel::kprintln!(
            "  mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, from {}",
            m[0], m[1], m[2], m[3], m[4], m[5],
            source.as_str()
        );
    }

    /// The frame scratch, taken exactly once (the caller holds `NET`
    /// and only asks while it is empty).
    pub fn scratch() -> (&'static mut [u8; thyra_net::RX_LEN], &'static mut [u8; thyra_net::TX_LEN]) {
        // SAFETY: fixed addresses nothing else references.
        unsafe {
            (
                &mut *(RX_SCRATCH as *mut [u8; thyra_net::RX_LEN]),
                &mut *(TX_SCRATCH as *mut [u8; thyra_net::TX_LEN]),
            )
        }
    }

    /// netd's stack, also inside ETH_SRAM: DTCM has no 8 KiB to spare.
    pub fn netd_stack() -> (*mut u8, usize) {
        ((board::ETH_SRAM.base + NETD_STACK_OFF) as *mut u8, NETD_STACK_LEN)
    }

    /// Wired MACs can listen to everything; true when it took effect.
    pub fn promiscuous(dev: &mut Dev, on: bool) -> bool {
        dev.set_promiscuous(on);
        true
    }
}

/// The board's radio, where it has one.
#[cfg(feature = "wifi-bcm43xx")]
mod wireless {
    use thyra_drivers::bcm43xx::wifi::{WifiDevice, WifiEth};
    use thyra_kernel::sync::Mutex;

    pub type Dev = WifiEth;

    /// The image's WiFi module, once attached; host type erased, so
    /// this crate never names an SD controller.
    static WIFI: Mutex<Option<&'static dyn WifiDevice>> = Mutex::new(None);

    /// Hand the IP stack the board's WiFi module. Called once at boot;
    /// `net` then runs on it after `wifi join`.
    pub fn attach(w: &'static dyn WifiDevice) {
        *WIFI.lock() = Some(w);
    }

    /// What the radio is doing, printed under `cat /dev/wlan0`. The
    /// module is asked rather than a cached flag read: a join that
    /// dropped is exactly the case worth reporting.
    pub fn status() {
        let Some(w) = *WIFI.lock() else {
            return thyra_kernel::kprintln!("  no WiFi module attached to this image");
        };
        let s = w.status();
        thyra_kernel::kprintln!(
            "  {}",
            match (s.up, s.joined) {
                (false, _) => "down (`wifi` brings the interface up)",
                (true, false) => "up, not joined (`wifi join <ssid> <passphrase>`)",
                (true, true) => "joined (`net` brings IP up over it)",
            }
        );
        // Only once joined: the module reports its station address as
        // zeroes until it has associated, and a zeroed MAC printed as
        // fact reads like a driver that lost it.
        if s.joined {
            let m = s.mac;
            thyra_kernel::kprintln!(
                "  mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                m[0], m[1], m[2], m[3], m[4], m[5]
            );
        }
    }

    /// The link is up once the module has joined and holds keys.
    pub fn up() -> Result<(Dev, [u8; 6]), &'static str> {
        let w = (*WIFI.lock()).ok_or("no WiFi module attached to this image")?;
        let s = w.status();
        if !s.joined {
            return Err("WiFi not joined (run `wifi join <ssid> <passphrase>`)");
        }
        Ok((WifiEth(w), s.mac))
    }

}

/// The board's socket, where it has one. The controller and its
/// physical layer chip are the board's; what the link negotiated is
/// asked of the chip rather than assumed, because the controller
/// cannot see it and has to be told.
#[cfg(feature = "eth-imx7")]
mod wired {
    use board_current as board;
    use thyra_drivers::imx7::{ccm, eth};
    use thyra_drivers::phy;
    use thyra_kernel::sched;

    pub type Dev = eth::Eth;

    /// The two clock gates the controller sits behind, from the
    /// offsets Linux's i.MX7 clock driver uses: the interconnect at
    /// 0x4060 is gate 6 and the controller's own at 0x4700 is gate 112.
    const CCGR_ENET_AXI: usize = 6;
    const CCGR_ENET1: usize = 112;

    /// The interconnect clock, used only when there is no management
    /// divider to inherit from the boot stage.
    const ENET_IPG_HZ: u32 = 250_000_000;

    pub fn up() -> Result<(Dev, [u8; 6]), &'static str> {
        // SAFETY: the two gates this controller needs, on this board.
        unsafe {
            ccm::ccgr_on(board::CCM.base, CCGR_ENET_AXI);
            ccm::ccgr_on(board::CCM.base, CCGR_ENET1);
        }
        // SAFETY: the address comes from the board tree, and the bus is
        // used here and then dropped.
        let mut bus = unsafe { eth::Fec::new(board::ENET1.base) };
        bus.mdio_setup(ENET_IPG_HZ);
        let addr = phy::find(&mut bus, board::ETH_PHY_ADDR).ok_or("no PHY on the management bus")?;
        let mut bmsr = 0;
        for _ in 0..40 {
            bmsr = phy::bmsr(&mut bus, addr);
            if bmsr & phy::BMSR_ANEG_DONE != 0 && bmsr & phy::BMSR_LINK != 0 {
                break;
            }
            sched::sleep_ms(100);
        }
        if bmsr & phy::BMSR_LINK == 0 {
            return Err("no link (cable?)");
        }
        let (speed, full_duplex) = phy::negotiated_gbit(&mut bus, addr);
        eth::Eth::up(board::ENET1.base, &board::ENET_DMA, speed, full_duplex)
    }

    /// What the socket is doing, printed under `cat /dev/eth0`: the
    /// clock gates, then the physical layer chip's own answer. Every
    /// line is read from hardware, because the half that can be wrong
    /// on its own is the half worth asking.
    pub fn status() {
        // SAFETY: reading this board's own clock gates.
        let (axi, ipg) = unsafe {
            (
                ccm::ccgr_is_on(board::CCM.base, CCGR_ENET_AXI),
                ccm::ccgr_is_on(board::CCM.base, CCGR_ENET1),
            )
        };
        thyra_kernel::kprintln!(
            "  clock gates: interconnect {}, controller {}",
            if axi { "open" } else { "SHUT" },
            if ipg { "open" } else { "SHUT" },
        );
        if !axi || !ipg {
            // Nothing on the management bus answers through a shut
            // gate, and reporting "no PHY" for that would be a lie.
            return thyra_kernel::kprintln!("  the management bus cannot be read through a shut gate");
        }
        // SAFETY: the address comes from the board tree, and the bus is
        // used here and then dropped.
        let mut bus = unsafe { eth::Fec::new(board::ENET1.base) };
        let mscr = bus.mdio_setup(ENET_IPG_HZ);
        let Some(addr) = phy::find(&mut bus, board::ETH_PHY_ADDR) else {
            return thyra_kernel::kprintln!(
                "  management divider {mscr:#06x}, no PHY answering (pads, clock or reset line)"
            );
        };
        // The link bit latches low across a drop, so a stale one would
        // report a cable that has since been plugged back in as absent.
        let _ = phy::bmsr(&mut bus, addr);
        let bmsr = phy::bmsr(&mut bus, addr);
        let link = bmsr & phy::BMSR_LINK != 0;
        thyra_kernel::kprintln!(
            "  phy {addr}: link {}, negotiation {}",
            if link { "UP" } else { "down (cable?)" },
            if bmsr & phy::BMSR_ANEG_DONE != 0 { "done" } else { "not finished" },
        );
        if link {
            let (speed, full_duplex) = phy::negotiated_gbit(&mut bus, addr);
            thyra_kernel::kprintln!(
                "  {} Mbit/s, {} duplex",
                speed.as_str(),
                if full_duplex { "full" } else { "half" }
            );
        }
    }

    /// Whether a cable is in and the far end is talking. Asked before
    /// anything is reset, so that preferring the socket over the radio
    /// costs nothing when there is no cable.
    pub fn carrier() -> bool {
        // SAFETY: as above; this only reads.
        let mut bus = unsafe { eth::Fec::new(board::ENET1.base) };
        // SAFETY: the gates, in case nothing has opened them yet.
        unsafe {
            ccm::ccgr_on(board::CCM.base, CCGR_ENET_AXI);
            ccm::ccgr_on(board::CCM.base, CCGR_ENET1);
        }
        bus.mdio_setup(ENET_IPG_HZ);
        let Some(addr) = phy::find(&mut bus, board::ETH_PHY_ADDR) else {
            return false;
        };
        // The link bit latches low across a drop, so a stale one would
        // report a cable that has since been plugged back in as absent.
        let _ = phy::bmsr(&mut bus, addr);
        phy::bmsr(&mut bus, addr) & phy::BMSR_LINK != 0
    }
}

/// One image, up to two links.
///
/// A board with both a socket and a radio does not choose between them
/// when it is built. Which one carries traffic depends on whether a
/// cable is in, and that is not knowable until the machine is running,
/// so the choice is made when the link comes up and can be overridden
/// by whoever is asking.
#[cfg(any(feature = "wifi-bcm43xx", feature = "eth-imx7"))]
mod link {
    use core::cell::UnsafeCell;

    #[cfg(feature = "wifi-bcm43xx")]
    pub use super::wireless::attach;

    /// Which links this image has, named so the shell can ask for one.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Want {
        /// Whichever is ready, the socket first.
        Either,
        #[cfg(feature = "eth-imx7")]
        Wired,
        #[cfg(feature = "wifi-bcm43xx")]
        Wireless,
    }

    /// The device the interface runs on. An enum rather than a trait
    /// object because the interface is generic over one device type and
    /// there are exactly two of them, both known at build time.
    pub enum Dev {
        #[cfg(feature = "eth-imx7")]
        Wired(super::wired::Dev),
        #[cfg(feature = "wifi-bcm43xx")]
        Wireless(super::wireless::Dev),
    }

    impl thyra_hal::EthDevice for Dev {
        fn send(&mut self, frame: &[u8]) -> bool {
            match self {
                #[cfg(feature = "eth-imx7")]
                Dev::Wired(d) => d.send(frame),
                #[cfg(feature = "wifi-bcm43xx")]
                Dev::Wireless(d) => d.send(frame),
            }
        }

        fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
            match self {
                #[cfg(feature = "eth-imx7")]
                Dev::Wired(d) => d.recv(out),
                #[cfg(feature = "wifi-bcm43xx")]
                Dev::Wireless(d) => d.recv(out),
            }
        }
    }

    /// Bring up the link `want` asks for.
    ///
    /// A named link is brought up or the failure is reported. Falling
    /// back to the other one would be worse than useless: somebody who
    /// names a link is telling us something we do not otherwise know,
    /// and quietly using the other one hides exactly the fault they
    /// were investigating.
    pub fn up(want: Want) -> Result<(Dev, [u8; 6]), &'static str> {
        match want {
            #[cfg(feature = "eth-imx7")]
            Want::Wired => super::wired::up().map(|(d, mac)| (Dev::Wired(d), mac)),
            #[cfg(feature = "wifi-bcm43xx")]
            Want::Wireless => super::wireless::up().map(|(d, mac)| (Dev::Wireless(d), mac)),
            Want::Either => either(),
        }
    }

    /// The socket first, and only when a cable is actually carrying: a
    /// wired link that is merely present is worse than a radio that has
    /// joined. Asking the physical layer chip whether it has carrier
    /// costs nothing and resets nothing, so the question is worth
    /// asking before either link is touched.
    fn either() -> Result<(Dev, [u8; 6]), &'static str> {
        #[cfg(feature = "eth-imx7")]
        if super::wired::carrier() {
            return super::wired::up().map(|(d, mac)| (Dev::Wired(d), mac));
        }
        #[cfg(feature = "wifi-bcm43xx")]
        return super::wireless::up().map(|(d, mac)| (Dev::Wireless(d), mac));
        #[cfg(not(feature = "wifi-bcm43xx"))]
        Err("no cable, and this image has no other link")
    }

    struct Scratch<T>(UnsafeCell<T>);
    // SAFETY: handed out exactly once, under the `NET` lock.
    unsafe impl<T> Sync for Scratch<T> {}

    static RX: Scratch<[u8; thyra_net::RX_LEN]> = Scratch(UnsafeCell::new([0; thyra_net::RX_LEN]));
    static TX: Scratch<[u8; thyra_net::TX_LEN]> = Scratch(UnsafeCell::new([0; thyra_net::TX_LEN]));
    static STACK: Scratch<[u8; 8192]> = Scratch(UnsafeCell::new([0; 8192]));

    pub fn scratch() -> (&'static mut [u8; thyra_net::RX_LEN], &'static mut [u8; thyra_net::TX_LEN]) {
        // SAFETY: see `Scratch`; a board with DDR keeps these in .bss.
        unsafe { (&mut *RX.0.get(), &mut *TX.0.get()) }
    }

    pub fn netd_stack() -> (*mut u8, usize) {
        (STACK.0.get() as *mut u8, 8192)
    }

    /// Only a wired controller can be told to listen to traffic that is
    /// not addressed to it; a radio joined to an access point cannot.
    pub fn promiscuous(_dev: &mut Dev, _on: bool) -> bool {
        false
    }

    /// Neither of this board's links comes with a settable clock.
    pub fn rtc_set(_y: u16, _mo: u8, _d: u8, _h: u8, _mi: u8, _s: u8) -> Option<bool> {
        None
    }
}

#[cfg(feature = "wifi-bcm43xx")]
pub use link::attach as attach_wifi;
#[cfg(feature = "wifi-bcm43xx")]
pub use wireless::status as wlan_status;
#[cfg(feature = "eth-imx7")]
pub use wired::status as eth_status;
#[cfg(any(feature = "eth-stm32h7", feature = "eth-xmc4", feature = "eth-mcxn"))]
pub use link::status as eth_status;

static NET: Mutex<Option<Netif<link::Dev>>> = Mutex::new(None);

fn now_ms() -> u32 {
    timer::ticks().wrapping_mul(10) // 100 Hz kernel tick
}

/// Link up and the interface built, no addresses yet. Returns the
/// error text for the shell on failure.
fn link_up(want: link::Want) -> Result<(), &'static str> {
    let mut net = NET.lock();
    if net.is_some() {
        return Ok(());
    }
    let (dev, mac) = link::up(want)?;
    let (rx, tx) = link::scratch();
    *net = Some(Netif::new(dev, mac, rx, tx, now_ms, sched::sleep_ms));
    drop(net); // netd polls under the same lock
    spawn_netd();
    Ok(())
}

// ---- datagrams to a task ---------------------------------------------------
//
// The stack keeps nothing: `Netif::poll` hands each packet to whoever
// called, and `netd` drains and drops whatever arrives between commands.
// A task that wants datagrams binds a port here and lends the ring they
// land in; every poller (`netd` and the commands) runs `dispatch` on
// what it pulls, so a datagram for a bound port is copied into that
// ring and its waiter is woken instead of the packet being dropped. The
// polls the stack does inside its own exchanges (DNS, SNTP) still drop
// what is not theirs; a stream that runs while `ntp` runs loses a
// window, and the verdict's counters show it.
//
// The ring is fixed slots so the producer (whoever holds `NET`, one at
// a time) and the consumer (the bound task) meet only on two atomics.
// The buffer is the caller's, so an image that never binds pays a few
// words for the table and nothing else.

/// Bytes one slot holds: an 8-byte record header and a full-size
/// datagram payload.
pub const UDP_SLOT: usize = 8 + 1536;
const UDP_PORTS: usize = 4;

/// A received datagram, as `UdpPort::recv` returns it.
#[derive(Clone, Copy)]
pub struct Datagram {
    pub src_ip: Ip,
    pub src_port: u16,
    pub len: usize,
}

/// A bound UDP port. Obtained from [`udp_bind`], lives forever.
pub struct UdpPort {
    port: core::sync::atomic::AtomicU16,
    buf: core::sync::atomic::AtomicPtr<u8>,
    slots: core::sync::atomic::AtomicUsize,
    head: core::sync::atomic::AtomicUsize,
    tail: core::sync::atomic::AtomicUsize,
    sem: thyra_kernel::sync::Semaphore,
    /// Datagrams that arrived with the ring full, or too large for a slot.
    pub dropped: core::sync::atomic::AtomicU32,
    /// Datagrams delivered into the ring.
    pub received: core::sync::atomic::AtomicU32,
}

impl UdpPort {
    const fn empty() -> Self {
        use core::sync::atomic::*;
        UdpPort {
            port: AtomicU16::new(0),
            buf: AtomicPtr::new(core::ptr::null_mut()),
            slots: AtomicUsize::new(0),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            sem: thyra_kernel::sync::Semaphore::new(0),
            dropped: AtomicU32::new(0),
            received: AtomicU32::new(0),
        }
    }

    /// Wait up to `timeout_ms` for a datagram and copy its payload into
    /// `out`, truncated to `out.len()`.
    pub fn recv(&self, out: &mut [u8], timeout_ms: u32) -> Option<Datagram> {
        use core::sync::atomic::Ordering::*;
        let ticks = (timeout_ms / (1000 / timer::TICK_HZ as u32)).max(1);
        if !self.sem.acquire_timeout(ticks) {
            return None;
        }
        let slots = self.slots.load(Relaxed);
        let tail = self.tail.load(Acquire);
        let base = self.buf.load(Relaxed);
        // SAFETY: the producer wrote this slot before releasing the
        // semaphore, and only this consumer advances `tail`.
        let slot = unsafe { core::slice::from_raw_parts(base.add(tail * UDP_SLOT), UDP_SLOT) };
        let len = u16::from_le_bytes([slot[0], slot[1]]) as usize;
        let src_port = u16::from_le_bytes([slot[2], slot[3]]);
        let src_ip = [slot[4], slot[5], slot[6], slot[7]];
        let n = len.min(out.len());
        out[..n].copy_from_slice(&slot[8..8 + n]);
        self.tail.store((tail + 1) % slots, Release);
        Some(Datagram { src_ip, src_port, len })
    }

    /// Called by a poller under `NET`: take a UDP packet for this port.
    fn deliver(&self, p: &Pkt, payload: &[u8]) {
        use core::sync::atomic::Ordering::*;
        let slots = self.slots.load(Relaxed);
        let head = self.head.load(Relaxed);
        let next = (head + 1) % slots;
        if next == self.tail.load(Acquire) || payload.len() > UDP_SLOT - 8 {
            self.dropped.fetch_add(1, Relaxed);
            return;
        }
        let base = self.buf.load(Relaxed);
        // SAFETY: the slot at `head` is free (the consumer has moved past
        // it) and no other producer runs: pollers hold `NET`.
        let slot = unsafe { core::slice::from_raw_parts_mut(base.add(head * UDP_SLOT), UDP_SLOT) };
        slot[0..2].copy_from_slice(&(payload.len() as u16).to_le_bytes());
        slot[2..4].copy_from_slice(&p.src_port.to_le_bytes());
        slot[4..8].copy_from_slice(&p.src_ip);
        slot[8..8 + payload.len()].copy_from_slice(payload);
        self.head.store(next, Release);
        self.received.fetch_add(1, Relaxed);
        self.sem.release();
    }
}

static PORTS: [UdpPort; UDP_PORTS] = [UdpPort::empty(), UdpPort::empty(), UdpPort::empty(), UdpPort::empty()];

/// Bind `port` and lend it `buffer`, which holds `buffer.len() /
/// UDP_SLOT` datagrams (at least two). Fails if the port is taken or
/// the table is full.
pub fn udp_bind(port: u16, buffer: &'static mut [u8]) -> Result<&'static UdpPort, &'static str> {
    use core::sync::atomic::Ordering::*;
    let slots = buffer.len() / UDP_SLOT;
    if port == 0 || slots < 2 {
        return Err("udp_bind: a port and at least two slots' worth of buffer");
    }
    if PORTS.iter().any(|q| q.port.load(Acquire) == port) {
        return Err("udp_bind: port already bound");
    }
    for q in PORTS.iter() {
        if q.port.compare_exchange(0, port, AcqRel, Acquire).is_ok() {
            q.buf.store(buffer.as_mut_ptr(), Relaxed);
            q.slots.store(slots, Relaxed);
            q.head.store(0, Relaxed);
            q.tail.store(0, Relaxed);
            return Ok(q);
        }
    }
    Err("udp_bind: no free port slot")
}

/// Hand a polled packet to a bound port if one wants it. Returns true
/// when the packet was consumed. Every poller calls this on what it
/// pulls, so bound ports see traffic whoever is holding the interface.
fn dispatch(n: &Netif<link::Dev>, p: &Pkt) -> bool {
    use core::sync::atomic::Ordering::Acquire;
    if p.proto != 17 {
        return false;
    }
    match PORTS.iter().find(|q| q.port.load(Acquire) == p.dst_port) {
        Some(q) => {
            q.deliver(p, n.payload(p));
            true
        }
        None => false,
    }
}

/// Poll the interface for the caller, dispatching datagrams for bound
/// ports on the way; what comes back is for the caller.
fn poll(n: &mut Netif<link::Dev>) -> Option<Pkt> {
    let p = n.poll()?;
    if dispatch(n, &p) {
        None
    } else {
        Some(p)
    }
}

/// Send one datagram; takes the interface for the moment of the send,
/// so it waits for a command that holds it.
pub fn udp_send(dst: Ip, dst_port: u16, src_port: u16, payload: &[u8]) -> bool {
    let mut guard = NET.lock();
    match guard.as_mut() {
        Some(n) if n.bound() => n.send_udp(dst, dst_port, src_port, payload),
        _ => false,
    }
}

/// Spawn the attendant on first bring-up; before `net` runs there is
/// no address to answer for and no lease to renew.
fn spawn_netd() {
    use core::sync::atomic::{AtomicBool, Ordering};
    static SPAWNED: AtomicBool = AtomicBool::new(false);
    if SPAWNED.swap(true, Ordering::AcqRel) {
        return;
    }
    let (stack, len) = link::netd_stack();
    // SAFETY: the adapter's stack region is referenced nowhere else and
    // lives forever.
    let r = unsafe { thyra_kernel::sched::spawn_raw("netd", netd_main, 0, stack, len, 3, 0) };
    if r.is_err() {
        kprintln!("netd: spawn failed (no thread slot)");
    }
}

/// The quiet-hours attendant: answers ARP/ping when no command holds
/// the interface, and renews the DHCP lease at half-life.
extern "C" fn netd_main(_: usize) {
    loop {
        sched::sleep_ms(20);
        let mut guard = NET.lock();
        let Some(n) = guard.as_mut() else {
            drop(guard);
            sched::sleep_ms(480);
            continue;
        };
        // Drain a small burst; a datagram for a bound port is delivered,
        // anything else drops on the floor.
        for _ in 0..8 {
            match n.poll() {
                None => break,
                Some(p) => {
                    dispatch(n, &p);
                }
            }
        }
        match n.dhcp_maintain() {
            Some(DhcpEvent::Renewed { lease_s }) => {
                kprintln!("netd: DHCP lease renewed, {lease_s} s");
            }
            Some(DhcpEvent::Lost) => {
                kprintln!("netd: DHCP lease expired, address dropped (run `net`)");
            }
            None => {}
        }
    }
}

/// Unix seconds to civil UTC (Howard Hinnant's civil_from_days).
fn civil(secs: u32) -> (u16, u8, u8, u8, u8, u8) {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (
        y as u16,
        m as u8,
        d as u8,
        (rem / 3600) as u8,
        (rem / 60 % 60) as u8,
        (rem % 60) as u8,
    )
}

// ---- shell commands ---------------------------------------------------------

thyra_cmd::command!("net", "net [eth|wifi|sniff|renew]: DHCP bring-up, status, sniffer", |args| {
    match args.trim() {
        // Naming a link is how a board with two is told which one to
        // use. A bare `net` prefers the socket when a cable is
        // carrying, which is the answer almost every time it differs.
        #[cfg(feature = "eth-imx7")]
        "eth" => match net_up_on(link::Want::Wired) {
            Ok(()) => {}
            Err(e) => kprintln!("net: {e}"),
        },
        #[cfg(feature = "wifi-bcm43xx")]
        "wifi" => match net_up_on(link::Want::Wireless) {
            Ok(()) => {}
            Err(e) => kprintln!("net: {e}"),
        },
        "sniff" => {
            if let Err(e) = link_up(link::Want::Either) {
                return kprintln!("net: {e}");
            }
            let mut guard = NET.lock();
            let n = guard.as_mut().unwrap();
            if !link::promiscuous(n.device(), true) {
                return kprintln!("net: sniff needs a wired MAC (this link cannot listen)");
            }
            let (mut frames, mut shown) = (0u32, 0u32);
            let mut buf = [0u8; 1600]; // one frame, top-of-command depth only
            let deadline = now_ms().wrapping_add(5000);
            while (now_ms().wrapping_sub(deadline) as i32) < 0 {
                match thyra_hal::EthDevice::recv(n.device(), &mut buf) {
                    None => sched::sleep_ms(2),
                    Some(len) => {
                        frames += 1;
                        if shown < 8 && len >= 14 {
                            shown += 1;
                            kprintln!(
                                "  {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} -> {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} type {:02x}{:02x} len {len}",
                                buf[6], buf[7], buf[8], buf[9], buf[10], buf[11],
                                buf[0], buf[1], buf[2], buf[3], buf[4], buf[5],
                                buf[12], buf[13],
                            );
                        }
                    }
                }
            }
            link::promiscuous(n.device(), false);
            kprintln!("sniffed 5 s: {frames} frame(s): {}", if frames > 0 { "PASS" } else { "FAIL" });
        }
        "renew" => {
            let mut guard = NET.lock();
            let Some(n) = guard.as_mut() else {
                return kprintln!("net: run `net` first");
            };
            match n.dhcp_renew() {
                Ok(lease_s) => kprintln!("lease renewed, {lease_s} s granted: PASS"),
                Err(e) => kprintln!("renew: {e}: FAIL"),
            }
        }
        "" => {
            if let Err(e) = net_up() {
                kprintln!("net: {e}");
            }
        }
        _ => kprintln!("usage: net [eth|wifi|sniff|renew]"),
    }
});

/// Link up, DHCP if not yet bound, status printed: what a bare `net`
/// does, over whichever link is ready.
pub fn net_up() -> Result<(), &'static str> {
    net_up_on(link::Want::Either)
}

/// The same, over the radio specifically.
///
/// This is what a successful join should call, and the distinction is
/// not pedantry: joining a network is a statement about which link to
/// use, and on a board that also has a socket with a cable in it,
/// asking for whichever link is ready would answer "the cable" and
/// quietly ignore what was just asked for.
#[cfg(feature = "wifi-bcm43xx")]
pub fn net_up_wifi() -> Result<(), &'static str> {
    net_up_on(link::Want::Wireless)
}

/// The same, over a named link. A link already up is left alone: the
/// interface holds one device and its address, and swapping either
/// underneath a running lease would be a different operation.
/// Bring the link up and acquire an address, for a task that wants the
/// network without a shell: the same sequence `net eth` runs.
pub fn up(want: link::Want) -> Result<(), &'static str> {
    net_up_on(want)
}

/// The interface's address once bound, or None.
pub fn ip() -> Option<Ip> {
    let guard = NET.lock();
    guard.as_ref().filter(|n| n.bound()).map(|n| n.ip())
}

pub use link::Want;

fn net_up_on(want: link::Want) -> Result<(), &'static str> {
    link_up(want)?;
    let mut guard = NET.lock();
    let n = guard.as_mut().expect("link_up filled it");
    let mac = n.mac();
    kprintln!(
        "mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
    );
    if !n.bound() {
        let t0 = now_ms();
        match n.dhcp_acquire() {
            Err(e) => {
                kprintln!("dhcp: {e}: FAIL");
                return Err(e);
            }
            Ok(lease) => {
                let ms = now_ms().wrapping_sub(t0);
                kprintln!("dhcp: leased {lease} s in {ms} ms");
            }
        }
    }
    kprintln!(
        "ip {} mask {} gw {} dns {}{}",
        fmt_ip(n.ip()),
        fmt_ip(n.mask()),
        fmt_ip(n.gw()),
        fmt_ip(n.dns()),
        if n.bound() { ": PASS" } else { "" },
    );
    if let Some(left) = n.lease_left_s() {
        kprintln!("lease: {left} s left (netd renews at half-life)");
    }
    Ok(())
}

thyra_cmd::command!("ntp", "ntp [server]: SNTP time, sets the RTC (UTC)", |args| {
    let host = if args.trim().is_empty() { "pool.ntp.org" } else { args.trim() };
    let mut guard = NET.lock();
    let Some(n) = guard.as_mut().filter(|n| n.bound()) else {
        return kprintln!("ntp: run `net` first");
    };
    let ip = match n.resolve(host) {
        Err(e) => return kprintln!("ntp: resolve {host}: {e}"),
        Ok(ip) => ip,
    };
    kprintln!("{host} is {}", fmt_ip(ip));
    match n.sntp(ip) {
        Err(e) => kprintln!("ntp: {e}: FAIL"),
        Ok(unix) => {
            let (y, mo, d, h, mi, s) = civil(unix);
            kprintln!("unix {unix}: {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC: PASS");
            match link::rtc_set(y, mo, d, h, mi, s) {
                None => {} // no RTC wired on this board
                Some(ok) => kprintln!(
                    "rtc {}: {}",
                    if ok { "set" } else { "not set" },
                    if ok { "PASS" } else { "FAIL" }
                ),
            }
        }
    }
});

thyra_cmd::command!("http", "http <host>[/path]: GET a page, print the body", |args| {
    let arg = args.trim();
    let arg = if arg.is_empty() { "example.com/" } else { arg };
    let (host, path) = match arg.find('/') {
        Some(i) => (&arg[..i], &arg[i..]),
        None => (arg, "/"),
    };
    let mut guard = NET.lock();
    let Some(n) = guard.as_mut().filter(|n| n.bound()) else {
        return kprintln!("http: run `net` first");
    };
    let ip = match n.resolve(host) {
        Err(e) => return kprintln!("http: resolve {host}: {e}"),
        Ok(ip) => ip,
    };
    kprintln!("{host} is {}, connecting :80", fmt_ip(ip));

    let mut c = match n.tcp_connect(ip, 80) {
        Err(e) => return kprintln!("http: {e}"),
        Ok(c) => c,
    };

    let mut req = [0u8; 256];
    let mut o = 0;
    for part in ["GET ", path, " HTTP/1.0\r\nHost: ", host, "\r\nConnection: close\r\n\r\n"] {
        req[o..o + part.len()].copy_from_slice(part.as_bytes());
        o += part.len();
    }
    if let Err(e) = n.tcp_send_all(&mut c, &req[..o]) {
        return kprintln!("http: {e}");
    }

    // Receive until FIN, 15 s overall; the stack hands over in-order
    // data only, already acknowledged.
    let (mut total, mut printed, mut fin) = (0usize, 0usize, false);
    let deadline = now_ms().wrapping_add(15000);
    loop {
        let left = deadline.wrapping_sub(now_ms()) as i32;
        if left <= 0 {
            break;
        }
        match n.tcp_recv(&mut c, left as u32) {
            Ok(p) => {
                total += p.payload_len;
                print_paced(n, &p, &mut printed);
            }
            Err(TcpEnd::Fin) => {
                fin = true;
                break;
            }
            Err(TcpEnd::Reset) => {
                kprintln!("http: RST from server");
                break;
            }
            Err(TcpEnd::Timeout) => break,
        }
    }
    if fin {
        n.tcp_close(&mut c);
    }
    kprintln!("");
    kprintln!(
        "http: {total} byte(s) received{}, {}",
        if printed < total { " (print capped at 4 KiB)" } else { "" },
        if fin { "closed cleanly: PASS" } else { "no FIN: FAIL" }
    );
});

// ---- speedtest --------------------------------------------------------------
// UDP throughput against tools/speedtest-peer.py: 3 s of upload blast
// (the peer counts), then 3 s of download flood (we count, the peer
// reports what it sent). Fixed ports: control 9900, upload sink 9901
// on the peer, download data to our 9902.

const SPEED_CTL_PORT: u16 = 9900;
const SPEED_SINK_PORT: u16 = 9901;
const SPEED_DATA_PORT: u16 = 9902;
const SPEED_TCP_PORT: u16 = 9904;
const SPEED_MS: u32 = 3000;
const SPEED_PAYLOAD: usize = 1400;

/// Leading unsigned decimal in `b`, with the rest of the slice.
fn take_u32(b: &[u8]) -> (u32, &[u8]) {
    let mut v = 0u32;
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        v = v.wrapping_mul(10).wrapping_add((b[i] - b'0') as u32);
        i += 1;
    }
    while i < b.len() && b[i] == b' ' {
        i += 1;
    }
    (v, &b[i..])
}

/// One control request to the peer; returns up to 63 payload bytes of
/// the first reply starting with `want`.
fn speed_ctl(
    n: &mut Netif<link::Dev>,
    peer: thyra_net::Ip,
    msg: &[u8],
    want: &[u8],
    wait_ms: u32,
) -> Option<([u8; 63], usize)> {
    for _ in 0..3 {
        if !n.send_udp(peer, SPEED_CTL_PORT, SPEED_CTL_PORT, msg) {
            continue;
        }
        let deadline = now_ms().wrapping_add(wait_ms);
        while (now_ms().wrapping_sub(deadline) as i32) < 0 {
            let Some(p) = poll(n) else {
                sched::sleep_ms(2);
                continue;
            };
            if p.proto != 17 || p.src_ip != peer || p.dst_port != SPEED_CTL_PORT {
                continue;
            }
            let d = n.payload(&p);
            if d.starts_with(want) {
                let mut out = [0u8; 63];
                let len = d.len().min(63);
                out[..len].copy_from_slice(&d[..len]);
                return Some((out, len));
            }
        }
    }
    None
}

fn kbps(bytes: u32, ms: u32) -> u32 {
    ((bytes as u64) * 8 / ms.max(1) as u64) as u32
}

fn print_rate(dir: &str, bytes: u32, ms: u32, got: u32, sent: u32) {
    let k = kbps(bytes, ms);
    let loss_pm = if sent > 0 { ((sent - got.min(sent)) as u64 * 1000 / sent as u64) as u32 } else { 0 };
    kprintln!(
        "{dir}: {got}/{sent} packets, {bytes} bytes in {ms} ms: {}.{:02} Mb/s, loss {}.{}%",
        k / 1000,
        k % 1000 / 10,
        loss_pm / 10,
        loss_pm % 10,
    );
}

thyra_cmd::command!("speedtest", "speedtest [peer-ip]: UDP up+down vs tools/speedtest-peer.py", |args| {
    let want = thyra_net::parse_ip(args.trim());
    let mut guard = NET.lock();
    let Some(n) = guard.as_mut().filter(|n| n.bound()) else {
        return kprintln!("speedtest: run `net` first");
    };

    // The peer speaks first (HELLO): its firewall then treats our
    // whole conversation as replies to flows it opened. The frame
    // also hands us its MAC (gleaned) and its address.
    kprintln!("waiting for the peer's HELLO (tools/speedtest-peer.py <board-ip>)...");
    let hello_deadline = now_ms().wrapping_add(15000);
    let peer = loop {
        if thyra_kernel::timer::reached(now_ms(), hello_deadline) {
            return kprintln!("speedtest: no HELLO within 15 s");
        }
        let Some(p) = poll(n) else {
            sched::sleep_ms(2);
            continue;
        };
        if p.proto == 17
            && p.dst_port == SPEED_CTL_PORT
            && n.payload(&p).starts_with(b"HELLO")
            && want.map_or(true, |ip| ip == p.src_ip)
        {
            break p.src_ip;
        }
    };
    n.send_udp(peer, SPEED_CTL_PORT, SPEED_CTL_PORT, b"READY");
    kprintln!("peer is {}", fmt_ip(peer));

    // ---- upload: we blast, the peer counts ----
    if speed_ctl(n, peer, b"TXRESET", b"OK", 1000).is_none() {
        return kprintln!("speedtest: peer not answering on {}:{SPEED_CTL_PORT}", fmt_ip(peer));
    }
    let payload = [0xA5u8; SPEED_PAYLOAD];
    let t0 = now_ms();
    let (mut sent, mut stalls) = (0u32, 0u32);
    while (now_ms().wrapping_sub(t0.wrapping_add(SPEED_MS)) as i32) < 0 {
        if n.send_udp(peer, SPEED_SINK_PORT, SPEED_DATA_PORT, &payload) {
            sent += 1;
        } else {
            stalls += 1; // TX ring full: drain a frame and retry
            poll(n);
        }
    }
    let up_ms = now_ms().wrapping_sub(t0).max(1);
    // Let the path drain: a three-second flood leaves seconds of
    // bufferbloat between here and a wireless peer.
    sched::sleep_ms(800);
    match speed_ctl(n, peer, b"TXSTAT", b"STAT ", 2500) {
        None => kprintln!("up: sent {sent}, but no STAT reply from the peer"),
        Some((buf, len)) => {
            let (got, rest) = take_u32(&buf[5..len]);
            let (bytes, _) = take_u32(rest);
            print_rate("up", bytes, up_ms, got, sent);
            if stalls > 0 {
                kprintln!("  ({stalls} TX-ring stalls)");
            }
        }
    }

    // ---- download: the peer pushes a TCP stream at us ----
    // UDP was tried first and the LAN itself vetoed it: sustained
    // wireless-to-wired UDP dies after a handful of packets (the
    // board's raw sniffer proved the frames never reach the wire),
    // while the reverse direction runs near line rate. TCP passes.
    n.send_udp(peer, SPEED_CTL_PORT, SPEED_CTL_PORT, b"TCPDOWN");
    let mut c = match n.tcp_accept(SPEED_TCP_PORT, 8000) {
        Err(e) => return kprintln!("down: {e}"),
        Ok(c) => c,
    };
    let (mut segs, mut bytes) = (0u32, 0u32);
    let mut first: Option<u32> = None;
    let mut last = now_ms();
    let deadline = now_ms().wrapping_add(SPEED_MS + 12000);
    // Each call waits at most 2 s: a stream that goes quiet for that
    // long is over, whatever the overall deadline says.
    loop {
        let left = deadline.wrapping_sub(now_ms()) as i32;
        if left <= 0 {
            break;
        }
        match n.tcp_recv(&mut c, (left as u32).min(2000)) {
            Ok(p) => {
                last = now_ms();
                first.get_or_insert(last);
                segs += 1;
                bytes += p.payload_len as u32;
            }
            Err(_) => break,
        }
    }
    n.tcp_close(&mut c);
    match first {
        None => kprintln!("down: connected, but no data arrived"),
        Some(t_first) => {
            let dn_ms = last.wrapping_sub(t_first).max(1);
            print_rate("down (tcp)", bytes, dn_ms, segs, segs);
        }
    }
});

/// The console drops bytes under sustained load: print in paced
/// chunks, cap the dump, keep counting.
fn print_paced(n: &Netif<link::Dev>, p: &Pkt, printed: &mut usize) {
    const CAP: usize = 4096;
    let data = n.payload(p);
    let show = data.len().min(CAP.saturating_sub(*printed));
    let mut i = 0;
    while i < show {
        let end = (i + 256).min(show);
        if let Ok(s) = core::str::from_utf8(&data[i..end]) {
            thyra_kernel::kprint!("{s}");
        }
        sched::sleep_ms(20);
        i = end;
    }
    *printed += show;
}
