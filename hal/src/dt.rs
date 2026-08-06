//! The device-tree vocabulary: typed nodes describing hardware.
//!
//! Two sources, one consumer API:
//! - **Compile-time** (MCU targets): board crates (`boards/*`) define
//!   `const` nodes, which cost nothing at runtime, are type-checked,
//!   and are greppable.
//! - **Runtime** (planned, Cortex-A/RISC-V): a flattened device tree from
//!   the bootloader (the `BootInfo::dtb` pointer) parsed into these same
//!   nodes, so drivers never know where a node came from.

/// A memory-mapped peripheral instance.
#[derive(Clone, Copy)]
pub struct MmioNode {
    pub base: usize,
    /// Interrupt-controller line, if the instance has one.
    pub irq: Option<u16>,
    /// Kernel/bus clock feeding the peripheral (for baud/timing math).
    pub clock_hz: u32,
}

/// A UART/USART instance.
#[derive(Clone, Copy)]
pub struct UartNode {
    pub mmio: MmioNode,
    /// log2 register spacing (16550-family variance).
    pub reg_shift: u8,
}

/// A reference to a GPIO line: a controller bank, a line within it, and a
/// function-select index. It is deliberately vendor-neutral *data*: what the
/// numbers mean (ST's lettered ports and "alternate functions", NXP's
/// IOMUX, a flat GPIO count) is the vendor layer's business, and so are
/// the pretty constructors: STM32's `pa(0)`/`pj(2)` dialect lives in
/// `thyra_drivers::stm32h7::pins`, not here.
#[derive(Clone, Copy)]
pub struct PinRef {
    /// GPIO controller bank index (vendor-defined ordering).
    pub port: u8,
    /// Line within the bank.
    pub pin: u8,
    /// Function-select index; 0 when the pin is plain GPIO.
    pub af: u8,
}

impl PinRef {
    pub const fn new(port: u8, pin: u8) -> Self {
        Self { port, pin, af: 0 }
    }

    /// Route the pin to function-select `af` (vendor-specific meaning).
    pub const fn af(self, af: u8) -> Self {
        Self { af, ..self }
    }
}

#[derive(Clone, Copy)]
pub struct LedNode {
    pub pin: PinRef,
    pub active_high: bool,
}

/// `led(pj(2))` is active-high unless `.active_low()` is applied.
pub const fn led(pin: PinRef) -> LedNode {
    LedNode { pin, active_high: true }
}

impl LedNode {
    pub const fn active_low(self) -> Self {
        Self { active_high: false, ..self }
    }
}

#[derive(Clone, Copy)]
pub struct ButtonNode {
    pub pin: PinRef,
    /// Level when pressed.
    pub active_high: bool,
}

/// `button(pc(13))` is pressed-high unless `.active_low()` is applied.
pub const fn button(pin: PinRef) -> ButtonNode {
    ButtonNode { pin, active_high: true }
}

impl ButtonNode {
    pub const fn active_low(self) -> Self {
        Self { active_high: false, ..self }
    }
}

/// A named memory region (shared IPC RAM, framebuffers, …).
#[derive(Clone, Copy)]
pub struct MemRegion {
    pub base: usize,
    pub len: usize,
}

/// One CPU core of the SoC, including cores this kernel does not run on.
/// On AMP parts each image describes the whole part, so `lscore` shows the
/// same picture from either side.
#[derive(Clone, Copy)]
pub struct CpuNode {
    /// Silkscreen/datasheet name for the core, e.g. "A7-0" or "M4".
    pub name: &'static str,
    /// Architecture string, matching what a kernel on it would report
    /// (e.g. "armv7-a", "armv7e-m", "riscv64").
    pub arch: &'static str,
    /// Nominal clock in MHz, 0 when it isn't a meaningful fixed number
    /// (emulated targets).
    pub mhz: u32,
    /// Cluster this core belongs to; `None` for cores outside the
    /// cluster topology (a companion MCU on an AMP part).
    pub cluster: Option<u8>,
    /// Core id, matched against `BootInfo::core_id` to mark which core is
    /// running this kernel.
    pub id: u8,
}

/// What kind of storage a [`MemNode`] describes. Kept coarse on purpose:
/// enough to explain an address map, not a memory-controller model.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MemKind {
    Dram,
    Sram,
    /// Tightly-coupled memory (ITCM/DTCM): core-private and core-speed.
    Tcm,
    Flash,
    /// Backup/retention domain that survives standby.
    Backup,
}

impl MemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MemKind::Dram => "DRAM",
            MemKind::Sram => "SRAM",
            MemKind::Tcm => "TCM",
            MemKind::Flash => "FLASH",
            MemKind::Backup => "BACKUP",
        }
    }
}

/// One entry of the SoC memory map, as `lsmem` prints it.
#[derive(Clone, Copy)]
pub struct MemNode {
    /// Datasheet name, e.g. "OCRAM" or "AXI SRAM".
    pub name: &'static str,
    pub kind: MemKind,
    pub base: usize,
    pub len: usize,
    /// Human-readable speed where the part documents one ("533 MHz",
    /// "core clock"); empty when it would be invented.
    pub speed: &'static str,
}

/// Declare a board's cores once, generating both the [`CpuNode`] table and
/// symbolic ids for placements.
///
/// ```ignore
/// thyra_hal::cpus! {
///     cluster A55 {
///         A55_0 { arch: "armv8-a", mhz: 1500 },
///         A55_1 { arch: "armv8-a", mhz: 1500 },
///     }
///     cluster M4 {
///         M4_0 { arch: "armv7e-m", mhz: 200 },
///     }
/// }
/// ```
///
/// Emits `CPUS` plus a `cpu` module of `u8` constants: cluster ids and
/// core ids, both numbered in declaration order, so `cpu::A55_0` and the
/// `CPUS` entry named `"A55_0"` can never disagree:
///
/// ```ignore
/// #[task(prio = 2, stack = 4096, on = cluster(cpu::A55))]
/// #[task(prio = 3, stack = 4096, on = cores(cpu::A55_0, cpu::M4_0))]
/// ```
///
/// Cores that belong to no cluster (a companion MCU, say) go in a
/// trailing `solo` group:
///
/// ```ignore
/// thyra_hal::cpus! {
///     cluster A7 { A7_0 { arch: "armv7-a", mhz: 792 },
///                  A7_1 { arch: "armv7-a", mhz: 792 } }
///     solo { M4 { arch: "armv7e-m", mhz: 200 } }
/// }
/// ```
///
/// Core ids must match what the platform puts in `BootInfo::core_id`, so
/// declaration order is the board's numbering: clustered cores first, in
/// cluster order, then the solo group.
#[macro_export]
macro_rules! cpus {
    (
        $( cluster $cl:ident { $( $core:ident { arch: $arch:expr, mhz: $mhz:expr } ),+ $(,)? } )*
        $( solo { $( $solo:ident { arch: $sarch:expr, mhz: $smhz:expr } ),+ $(,)? } )?
    ) => {
        pub mod cpu {
            $crate::__cpu_ids!(0u8; $($cl)*);
            $crate::__cpu_ids!(0u8; $($($core)+)* $($($solo)+)?);
        }

        pub const CPUS: [$crate::dt::CpuNode;
            $crate::__cpu_count!($($($core)+)* $($($solo)+)?)] = [
            $($(
                $crate::dt::CpuNode {
                    name: stringify!($core),
                    arch: $arch,
                    mhz: $mhz,
                    cluster: Some(cpu::$cl),
                    id: cpu::$core,
                },
            )+)*
            $($(
                $crate::dt::CpuNode {
                    name: stringify!($solo),
                    arch: $sarch,
                    mhz: $smhz,
                    cluster: None,
                    id: cpu::$solo,
                },
            )+)?
        ];
    };
}

/// Numbers a list of identifiers from `$n` upwards. Implementation detail
/// of [`cpus!`].
#[macro_export]
#[doc(hidden)]
macro_rules! __cpu_ids {
    ($n:expr;) => {};
    ($n:expr; $head:ident $($tail:ident)*) => {
        pub const $head: u8 = $n;
        $crate::__cpu_ids!($n + 1u8; $($tail)*);
    };
}

/// Counts identifiers. Implementation detail of [`cpus!`].
#[macro_export]
#[doc(hidden)]
macro_rules! __cpu_count {
    () => { 0usize };
    ($head:ident $($tail:ident)*) => { 1usize + $crate::__cpu_count!($($tail)*) };
}
