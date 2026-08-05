//! Shared cross-core communication layout and helpers for the examples
//! that talk between cores (`channel`, `shell`): the layout lives in ONE
//! place, typed, instead of hex offsets scattered per example.
//!
//! Offsets are relative to the platform's `shared_ipc` region (on the
//! DISCO: `board::SHARED_SRAM + APP_IPC_OFF`). Local-mode (single-kernel)
//! statics keep the same API on QEMU.

use thyra_kernel::ipc::{self, Channel};
use thyra_kernel::task::Placement;

// ---- messages --------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Job {
    pub id: u32,
    pub n: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Reply {
    pub id: u32,
    pub is_prime: bool,
    pub cost_ticks: u32,
}

pub type JobChan = Channel<Job, 8>;
pub type ReplyChan = Channel<Reply, 8>;

// ---- layout ----------------------------------------------------------------

const JOBS_OFF: usize = 0x000;
const REPLIES_OFF: usize = 0x400;
pub const PSQ_OFF: usize = 0x800;
pub const PSR_OFF: usize = 0xC00;
/// App scratch begins past the platform's clock slot (+0x1000).
pub const PEER_READY_OFF: usize = 0x1004;
/// "Remote shell session closed" flag: the CM4 side writes 1 when its
/// session exits, the CM7's `connect` sees it and detaches.
pub const SHELL_EOF_OFF: usize = 0x1008;
/// Keystroke tunnel for the remote (CM4) shell session.
pub const SHELL_KEYS_OFF: usize = 0x1100;

/// The session-closed flag's address, when this system has a peer.
pub fn shell_eof_flag() -> Option<*mut u32> {
    ipc::shared_region().map(|base| (base + SHELL_EOF_OFF) as *mut u32)
}

pub type KeyChan = Channel<u8, 64>;

// ---- peer control channel --------------------------------------------------
// A versioned request/reply protocol: everything the console core can do
// to a local thread it can ask a peer to do. Version mismatches are
// refused, never guessed at; the wire structs are append-only, like the
// app ABI table.

pub const CTLQ_OFF: usize = 0x1200;
pub const CTLR_OFF: usize = 0x1280;
pub const CTLD_OFF: usize = 0x1300;

pub const CTL_VERSION: u8 = 1;

/// Restart the peer's kernel (lands in its boot gate; whether it comes
/// back up is the gate owner's call).
pub const OP_RESTART: u8 = 1;
/// Kill thread `arg` on the peer.
pub const OP_KILL: u8 = 2;
/// A TAP2 app image follows on the data channel (name chunk, then payload
/// chunks); the peer loads and spawns it.
pub const OP_SPAWN: u8 = 3;

pub const ST_OK: u8 = 0;
pub const ST_ERR: u8 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CtlRequest {
    pub version: u8,
    pub op: u8,
    pub arg: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CtlReply {
    pub op: u8,
    pub status: u8,
    pub value: u32,
}

pub const CTL_CHUNK: usize = 56;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CtlData {
    pub len: u8,
    pub last: u8,
    pub data: [u8; CTL_CHUNK],
}

pub type CtlReqChan = Channel<CtlRequest, 2>;
pub type CtlRepChan = Channel<CtlReply, 2>;
pub type CtlDataChan = Channel<CtlData, 8>;

/// The control channel triple, present only when a peer exists (unlike
/// the job channels there is no local mode: controlling yourself is
/// what the shell already is).
pub fn ctl_channels() -> Option<(&'static CtlReqChan, &'static CtlRepChan, &'static CtlDataChan)> {
    ipc::shared_region().map(|base| {
        // SAFETY: platform-reserved region; requester (console core) and
        // server (peer) are the only pair per channel.
        unsafe {
            (
                Channel::at(base + CTLQ_OFF),
                Channel::at(base + CTLR_OFF),
                Channel::at(base + CTLD_OFF),
            )
        }
    })
}

static LOCAL_KEYS: KeyChan = Channel::new();

pub fn key_channel() -> &'static KeyChan {
    match ipc::shared_region() {
        // SAFETY: platform-reserved region; connect/serve are the only pair.
        Some(base) => unsafe { Channel::at(base + SHELL_KEYS_OFF) },
        None => &LOCAL_KEYS,
    }
}

static LOCAL_JOBS: JobChan = Channel::new();
static LOCAL_REPLIES: ReplyChan = Channel::new();

pub fn channels() -> (&'static JobChan, &'static ReplyChan) {
    match ipc::shared_region() {
        // SAFETY: the platform reserves this region for IPC; requester and
        // worker are the only producer/consumer pair per channel.
        Some(base) => unsafe {
            (Channel::at(base + JOBS_OFF), Channel::at(base + REPLIES_OFF))
        },
        None => (&LOCAL_JOBS, &LOCAL_REPLIES),
    }
}

/// Worker lives on cluster 1 when this is an AMP system (H745 CM4), or
/// alongside the requester when there's a single kernel (QEMU).
pub fn worker_placement() -> Placement {
    if ipc::shared_region().is_some() {
        Placement::cluster(1)
    } else {
        Placement::core(0)
    }
}

pub fn is_prime(n: u64) -> bool {
    if n < 2 || n % 2 == 0 {
        return n == 2;
    }
    let mut i = 3;
    while i * i <= n {
        if n % i == 0 {
            return false;
        }
        i += 2;
    }
    true
}
