//! The pico-pi-imx7 showcase app. Booting it prints a guided tour of
//! everything the board can do and leaves you at the shell to try each;
//! the `board` command reprints the tour with a live status line.
//!
//! The features themselves (WiFi and the IP stack, the Cortex-M4 peer,
//! the CAAM RNG) are implemented in the board's bsp and in
//! thyra-platform and are present in the image regardless; this app is
//! the front door to them, and the template for the other boards.

#![no_std]

use thyra_kernel::prelude::*;

// The showcase leaves you at the interactive shell, so this image's
// default app (init) is the shell; `spawn_all` brings up the platform
// userland and the welcome tour alongside it. (The base examples crate
// is not linked here, so the board app registers the shell itself.)
thyra_kernel::default_app!("shell", thyra_shell::spawn_hook);

/// The board image's entry. Spawns every registered `#[task]`: the
/// platform userland (the exec fallback that runs `/rom/...` programs,
/// tab completion, the filesystem ABI, the network daemon) and the
/// welcome tour below.
pub fn spawn_all(core: CoreId, cluster: ClusterId) {
    thyra_kernel::task::spawn_registered(core, cluster);
}

#[task(name = "board-welcome", prio = 3, stack = 4096, on = core(0))]
fn welcome(_: usize) {
    // Let the boot banner and the platform's bring-up land first.
    sleep_ms(500);
    tour();
}

fn tour() {
    kprintln!("");
    kprintln!("=== pico-pi-imx7 board showcase ===");
    kprintln!("An i.MX7 with a Cortex-A7 (this shell) and a Cortex-M4 companion.");
    kprintln!("Everything this board offers, and how to try it:");
    kprintln!("");
    kprintln!("  hardware RNG   caam                 read the CAAM TRNG");
    kprintln!("  WiFi           wifi join <ssid> <key>   join a WPA2 network");
    kprintln!("                 net | ntp | http | speedtest   then use the link");
    kprintln!("  Cortex-M4      core start           bring the M4 up");
    kprintln!("                 prime <n>            compute a prime ON the M4");
    kprintln!("                 connect              open a shell into the M4");
    kprintln!("  programs       /rom/hello | /rom/top   run a built-in app");
    kprintln!("  system         ps | uptime | board this app's status");
    kprintln!("");
    kprintln!("type 'help' for every command.");
}

thyra_cmd::command!("board", "board: this board's features and a live status line", |_| {
    tour();
    let up = timer::ticks() / timer::TICK_HZ as u32;
    let mut threads = 0u32;
    sched::threads(|_, _, _, _, _| threads += 1);
    kprintln!("status: up {up} s, {threads} threads running.");
});
