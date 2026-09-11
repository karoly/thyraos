//! `kill`: end a thread, on this core or on a peer.
//!
//! The protection lives in the kernel, not here: the idle thread and
//! the calling thread are refused there, so no program can end the
//! system by passing the wrong number, and a program cannot silently
//! end itself either. This only has to name the thread and report what
//! the kernel said.
//!
//! `kill c1 7` reaches a peer core, over whatever transport the board
//! has. An image with no transport to that core says so, which is a
//! different answer from the peer refusing, and the two are worth
//! telling apart when a core has stopped answering.

#![no_std]
#![no_main]

use core::fmt::Write;
use thyra_api::{AbiError, Api, ThyraApi};

const OK: i32 = 0;
const USAGE: i32 = 2;
const REFUSED: i32 = 3;

const MAX_CORES: u32 = 8;

/// What [`AbiCoreInfo::cluster`] holds for a core in no cluster.
const NO_CLUSTER: u32 = u32::MAX;

/// This core's id and cluster.
fn me(api: &Api) -> (u32, u32) {
    for c in 0..MAX_CORES {
        match api.core_info(c) {
            Some(core) if core.is_self != 0 => return (core.id, core.cluster),
            Some(_) => continue,
            None => break,
        }
    }
    (0, NO_CLUSTER)
}

/// Whether `core` is scheduled by this kernel, in which case naming it
/// means nothing: thread ids are kernel-wide, and a cluster is the set
/// of cores one kernel schedules.
fn shares_this_kernel(api: &Api, core: u32, mine: (u32, u32)) -> bool {
    if core == mine.0 {
        return true;
    }
    if mine.1 == NO_CLUSTER {
        return false;
    }
    for c in 0..MAX_CORES {
        match api.core_info(c) {
            Some(t) if t.id == core => return t.cluster == mine.1,
            Some(_) => continue,
            None => break,
        }
    }
    false
}

// The loader passes a table it owns and keeps alive for the
// program's life; that is the entry point's contract, and the
// pointer is checked below before anything is read through it.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[no_mangle]
pub extern "C" fn app_main(raw: *const ThyraApi) -> i32 {
    // SAFETY: the loader passes the kernel's live table.
    let Ok(api) = (unsafe { Api::from_raw(raw) }) else {
        return 1;
    };
    let mut buf = [0u8; 64];
    let args = api.args(&mut buf);
    let mut w = args.split_whitespace();
    let (first, second) = (w.next(), w.next());

    let mine = me(&api);
    let here = mine.0;
    let (core, id) = match (first, second) {
        (Some(c), Some(id)) if c.starts_with('c') => {
            let (Ok(core), Ok(id)) = (c[1..].parse::<u32>(), id.parse::<u32>()) else {
                api.print("usage: kill [cN] <id>\n");
                return USAGE;
            };
            // Naming a core this kernel schedules says nothing: its
            // thread ids are the ones `ps` just printed, and `kill 3`
            // is the whole instruction. Refusing with the right form
            // teaches that; killing anyway would leave the impression
            // that `cN` had selected something.
            if shares_this_kernel(&api, core, mine) {
                let _ = writeln!(api.out(), "c{core} shares this kernel; plain `kill {id}`");
                return USAGE;
            }
            (core, id)
        }
        (Some(id), None) => match id.parse::<u32>() {
            Ok(id) => (here, id),
            Err(_) => {
                api.print("usage: kill [cN] <id>\n");
                return USAGE;
            }
        },
        _ => {
            api.print("usage: kill [cN] <id>\n");
            return USAGE;
        }
    };

    match api.kill(core, id) {
        Ok(()) if core == here => {
            let _ = writeln!(api.out(), "thread {id} killed");
            OK
        }
        Ok(()) => {
            let _ = writeln!(api.out(), "thread {id} killed on c{core}");
            OK
        }
        Err(AbiError::Unsupported) => {
            let _ = writeln!(api.out(), "no transport to core {core} in this image");
            REFUSED
        }
        Err(AbiError::Io) => {
            let _ = writeln!(api.out(), "c{core} refused or did not answer");
            REFUSED
        }
        Err(AbiError::Inval) => {
            let _ = writeln!(api.out(), "kill {id}: no such thread");
            REFUSED
        }
        // Perm: the idle thread, this program's own thread, or a slot
        // holding nothing.
        Err(_) => {
            let _ = writeln!(api.out(), "kill {id}: refused (idle, itself, or an empty slot)");
            REFUSED
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
