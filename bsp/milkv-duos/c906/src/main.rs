//! ThyraOS on the Milk-V Duo S (SOPHGO SG2000, T-Head C906 @ 1 GHz).
//!
//! Chainloaded by U-Boot into supervisor mode with OpenSBI beneath, so
//! the riscv64 arch crate works unchanged: SBI provides the timer, the
//! console is a Synopsys 16550 whose divisor U-Boot already programmed.
//!
//! Run: `cargo xtask run duos` (builds an image to copy onto the SD card
//! see bsp/milkv-duos/README.md for the U-Boot incantation).

#![no_std]
#![no_main]

use board_current as board;
use thyra_drivers::uart16550::Uart16550;
use thyra_kernel::BootInfo;

static UART: Uart16550 =
    unsafe { Uart16550::new(board::CONSOLE.mmio.base, board::CONSOLE.reg_shift as usize) };

fn putc(b: u8) {
    UART.write_byte(b);
}







/// Poll the UART at tick rate, used only when the PLIC is unusable.
static INPUT_PUMP: thyra_kernel::task::Task<8192> = thyra_kernel::task::Task::new();

fn input_pump() {
    loop {
        while let Some(b) = UART.read_byte() {
            thyra_kernel::console::stdin_push(b);
        }
        thyra_kernel::sched::sleep(2);
    }
}

/// Context 1 is hart 0 in S-mode; context 0 is hart 0 in M-mode and
/// belongs to OpenSBI. From the SG2000 device tree's `plic` node.
const PLIC_CONTEXT_S_MODE: usize = 1;

/// Walk the PLIC's register windows one at a time, announcing each
/// address BEFORE touching it. Console writes poll the transmit
/// register, so the announcement has physically left the UART before
/// the access happens: the last address printed without a value beside
/// it is the exact register that stalls the core.
///
/// Runs late and at high priority, so it cannot be starved and so
/// there is time to attach a terminal and watch it live. The offsets
/// climb from the cheapest window to the one `init_plic` used, which
/// tells us whether the whole block is closed or only part of it.
static PLIC_SCAN: thyra_kernel::task::Task<4096> = thyra_kernel::task::Task::new();

fn plic_scan() {
    thyra_kernel::sched::sleep_ms(100_000);
    let base = board::PLIC.base;
    const PROBES: [(usize, &str); 6] = [
        (0x0000_0004, "priority[1]"),
        (0x0000_1000, "pending[0]"),
        (0x0000_2000, "enable ctx0"),
        (0x0000_2080, "enable ctx1"),
        (0x0020_0000, "threshold ctx0"),
        (0x0020_1000, "threshold ctx1"),
    ];
    thyra_kernel::kprintln!("plic-scan: base {base:#x}, reading 6 windows");
    for (off, what) in PROBES {
        thyra_kernel::kprintln!("plic-scan: reading +{off:#x} ({what})");
        let v = unsafe { core::ptr::read_volatile((base + off) as *const u32) };
        thyra_kernel::kprintln!("plic-scan:   +{off:#x} = {v:#010x}");
    }
    thyra_kernel::kprintln!("plic-scan: all six reads completed");

    // Reads are fine, so the earlier hang is in what came next. Take
    // the remaining steps one at a time, announcing each before doing
    // it, so whichever one stops the board names itself.
    //
    // The order matters and is the opposite of what `init_plic` did.
    // That enabled `sie.SEIE` while the threshold was open and before
    // any handler existed, so the first pending source would trap into
    // a kernel with nothing to dispatch to. Here the enable bits are
    // read first, the threshold is dropped second, and SEIE comes
    // last, after we know what is pending.
    let src44_word = base + 0x2000 + 0x80 + 4; // ctx1, sources 32..63
    thyra_kernel::kprintln!("plic-scan: reading ctx1 enable word for source 44");
    let en = unsafe { core::ptr::read_volatile(src44_word as *const u32) };
    thyra_kernel::kprintln!("plic-scan:   ctx1 enable[32..63] = {en:#010x} (bit 12 is source 44)");

    thyra_kernel::kprintln!("plic-scan: reading pending word for sources 32..63");
    let pend = unsafe { core::ptr::read_volatile((base + 0x1004) as *const u32) };
    thyra_kernel::kprintln!("plic-scan:   pending[32..63] = {pend:#010x}");

    thyra_kernel::kprintln!("plic-scan: writing threshold ctx1 = 0 (unmask)");
    unsafe { core::ptr::write_volatile((base + 0x201000) as *mut u32, 0) };
    let t = unsafe { core::ptr::read_volatile((base + 0x201000) as *const u32) };
    thyra_kernel::kprintln!("plic-scan:   threshold ctx1 now {t:#x}; writes work = {}", t == 0);

    thyra_kernel::kprintln!("plic-scan: claiming without enabling SEIE");
    let claimed = unsafe { core::ptr::read_volatile((base + 0x201004) as *const u32) };
    thyra_kernel::kprintln!("plic-scan:   claim returned {claimed}");
    if claimed != 0 {
        unsafe { core::ptr::write_volatile((base + 0x201004) as *mut u32, claimed) };
        thyra_kernel::kprintln!("plic-scan:   completed {claimed}");
    }

    // Source 44 is pending while its enable bit is clear, which is why
    // claim returned nothing and why the board is still alive. So the
    // UART is asserting for a reason ThyraOS never asked for. Ask the
    // UART itself what it wants.
    //
    // This is a Synopsys DW APB UART, not a plain 16550. Its interrupt
    // identification register reports 0x07 for "busy detect", a
    // condition invented by Synopsys and cleared ONLY by reading their
    // status register at 0x1F. A generic 16550 driver cannot clear it,
    // so enabling the source in the PLIC gives an interrupt that
    // re-asserts forever: the trap handler never returns and the
    // console dies. That is what happened, and it looked exactly like
    // a stalled bus from the outside.
    let ubase = board::CONSOLE.mmio.base;
    let shift = board::CONSOLE.reg_shift as usize;
    let ureg = |i: usize| (ubase + (i << shift)) as *const u32;
    let iir = unsafe { core::ptr::read_volatile(ureg(2)) } & 0x0f;
    thyra_kernel::kprintln!("plic-scan: uart IIR = {iir:#x} (0x7 means Synopsys busy-detect)");
    let usr = unsafe { core::ptr::read_volatile(ureg(0x1f)) };
    thyra_kernel::kprintln!("plic-scan: uart USR = {usr:#x} (reading it clears busy-detect)");
    let iir2 = unsafe { core::ptr::read_volatile(ureg(2)) } & 0x0f;
    thyra_kernel::kprintln!("plic-scan: uart IIR after USR read = {iir2:#x} (0x1 means no interrupt)");
    let pend2 = unsafe { core::ptr::read_volatile((base + 0x1004) as *const u32) };
    thyra_kernel::kprintln!("plic-scan: pending[32..63] now {pend2:#010x} (was 0x00001000)");

    thyra_kernel::kprintln!("plic-scan: restoring threshold ctx1 = 7 and stopping");
    unsafe { core::ptr::write_volatile((base + 0x201000) as *mut u32, 7) };
    thyra_kernel::kprintln!("plic-scan: done, board still alive");
}

fn platform_tasks() {
    if let (Some(irq), true) = (
        board::CONSOLE.mmio.irq,
        thyra_arch_riscv64::init_plic(board::PLIC.base, PLIC_CONTEXT_S_MODE),
    ) {
        // Clear whatever the boot chain left latched BEFORE enabling
        // the source. See `uart_rx_isr` for why this line exists.
        UART.clear_busy_detect();
        UART.enable_rx_interrupt();
        thyra_kernel::irq::register(
            thyra_arch_riscv64::EXTERNAL_BASE + irq as usize,
            uart_rx_isr,
        );
    } else {
        thyra_kernel::kprintln!("console: no usable PLIC, falling back to polled receive");
        INPUT_PUMP.spawn("input-pump", 3, input_pump).unwrap();
    }
}

/// Drain the UART into the kernel's stdin, in interrupt context.
///
/// The first line is the one that matters, and it took a day to find.
/// This is a Synopsys DW APB UART, not a plain 16550, and it raises a
/// "busy detect" interrupt that draining the receive FIFO does not
/// clear; only reading the Synopsys status register does. The T-Head
/// PLIC latches its sources, so an interrupt that is never cleared is
/// re-raised the instant this handler returns, and the handler runs
/// forever. From outside that looks like a dead board, which is how it
/// was misread as "the PLIC stalls the core" for most of a day.
fn uart_rx_isr() {
    UART.clear_busy_detect();
    while let Some(b) = UART.read_byte() {
        thyra_kernel::console::stdin_push(b);
    }
}

fn irq_init() {
    thyra_arch_riscv64::init_irqs_and_timer(board::TIMEBASE_HZ);
}

fn no_notify() {}

#[cfg(feature = "application")]
use application::spawn_all;
#[cfg(feature = "examples")]
use thyra_examples::spawn_all;
#[cfg(not(any(feature = "application", feature = "examples")))]
compile_error!("build through `cargo xtask` (or enable the `application` feature)");

/// The `time` CSR runs at the platform timebase, independent of the
/// core clock, so cycles-per-tick gives the real frequency.
fn measure_cpu_hz() -> u32 {
    thyra_arch_riscv64::measure_cpu_hz(board::TIMEBASE_HZ as u32)
}

/// Chainloaded by U-Boot's `go`, which calls us as `entry(argc, argv)`,
/// *not* with OpenSBI's `(hartid, dtb)` pair that `boot.s` documents and
/// that QEMU's direct `-kernel` entry really does provide. So `a1` here
/// is an argument vector, not a device tree: report no DTB rather than a
/// pointer that looks plausible and would mislead the FDT parser when it
/// lands. Getting a real one means asking U-Boot for `fdtcontroladdr`.
#[no_mangle]
extern "C" fn kmain(_argc: usize, _argv: usize) -> ! {
    thyra_kernel::console::register(putc);
    thyra_kernel::banner();
    thyra_kernel::main(&BootInfo {
        arch: "riscv64",
        platform: "milkv-duos",
        dtb: 0,
        irq_init,
        sync_code: thyra_arch_riscv64::sync_code,
        idle: thyra_arch_riscv64::wait_for_interrupt,
        park: thyra_arch_riscv64::park,
        reboot: thyra_arch_riscv64::reboot,
        preemptive: true,
        measure_cpu_hz,
        cpus: &board::CPUS,
        memories: &board::MEMORIES,
        core_id: 0,
        cluster_id: 0,
        shared_ipc: 0,
        irq_register: thyra_arch_riscv64::irq_register,
        ipc_notify: no_notify,
        app_tasks: spawn_all,
        platform_tasks,
        cores: 1,
        sched_api: thyra_arch_riscv64::SCHED_API,
    })
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    thyra_kernel::kprintln!("\nKERNEL PANIC: {info}");
    thyra_arch_riscv64::park()
}
