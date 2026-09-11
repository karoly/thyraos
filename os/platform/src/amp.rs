//! Cross-core management plane: the worker that computes primes on a
//! peer core, the every-core `ps` view, remote-shell tunnelling
//! (`connect`), and the versioned peer-control protocol (restart, kill,
//! spawn-over-shared-memory). Board-independent: it works on any image
//! that declares a shared IPC region, and is a no-op single-kernel
//! fallback everywhere else.

use thyra_kernel::prelude::*;

use crate::comm::{channels, is_prime, worker_placement, Job, Reply};
use crate::{resolve, with_volume};

// ---- prime worker (may live on the other core) -----------------------------

#[task(name = "wrk", prio = 3, stack = 8192, on = worker_placement())]
fn wrk_main(_: usize) {
    let (jobs, replies) = channels();
    // First act on an AMP peer: raise the ready flag (diagnostics only).
    if let Some(base) = ipc::shared_region() {
        unsafe { core::ptr::write_volatile((base + crate::comm::PEER_READY_OFF) as *mut u32, 1) };
    }
    loop {
        let job = jobs.recv();
        let t0 = timer::ticks();
        let p = is_prime(job.n);
        replies.send(Reply { id: job.id, is_prime: p, cost_ticks: timer::ticks().wrapping_sub(t0) });
    }
}

#[task(name = "chan-init", prio = 1, stack = 2048, on = Placement::core(0))]
fn chan_init(_: usize) {
    // Owning side brings the channels up once, then exits.
    let (jobs, replies) = channels();
    jobs.reset();
    replies.reset();
    let (psq, psr) = ps_channels();
    psq.reset();
    psr.reset();
    crate::comm::key_channel().reset();
    if let Some((ctlq, ctlr, ctld)) = crate::comm::ctl_channels() {
        ctlq.reset();
        ctlr.reset();
        ctld.reset();
    }
    // lscore's peer state comes from asking, not from the core table.
    thyra_shell::set_peer_probe(probe_peer);
    // Apps see peer thread tables through the same query protocol.
    thyra_kernel::api::set_peer_table_hook(peer_table_hook);
    // `ps` shows every reachable core; `kill cN <id>` reaches peers,
    // for the shell and for an app, through the one kernel hook.
    thyra_shell::set_ps_all(ps_all);
    thyra_kernel::api::set_peer_kill_hook(peer_kill);
}

/// The ps channels are one producer/consumer pair, but their client
/// side now has several possible callers (shell commands, and the API
/// peer-table hook running in an app's thread): one lock serializes
/// them so request/reply pairing stays intact.
static PS_CLIENT: thyra_kernel::sync::Mutex<()> = thyra_kernel::sync::Mutex::new(());

/// Ask the peer for its thread table and report only whether it
/// answered: `lscore`'s evidence, gathered the way `ps` gathers its
/// rows. Only the console core owns the query direction.
pub fn probe_peer(_core: u8) -> Option<thyra_shell::PeerState> {
    use thyra_shell::PeerState;
    if ipc::shared_region().is_none() || task::current_core().0 != 0 {
        return None;
    }
    let _client = PS_CLIENT.lock();
    let (psq, psr) = ps_channels();
    while psr.try_recv().is_some() {}
    if psq.try_send(PsRequest { _pad: 0 }).is_err() {
        return Some(PeerState::Silent);
    }
    // The peer's first measurement takes a quarter second; be patient.
    match psr.recv_timeout(500) {
        None => Some(PeerState::Silent),
        Some(mut e) => {
            let measured_hz = e.cpu_hz;
            // Drain the full response so the next query starts clean.
            while e.last == 0 {
                match psr.recv_timeout(100) {
                    Some(next) => e = next,
                    None => break,
                }
            }
            Some(PeerState::Answering { measured_hz })
        }
    }
}

/// Remote shell server: a full shell session on the peer core, fed by the
/// keystroke tunnel; its output rides the log ring home. Cluster 1 exists
/// only on AMP parts, so single-kernel boards simply never spawn it: the
/// `peer-kernel` feature keeps its 8 KiB stack out of their images too.
#[cfg(feature = "peer-kernel")]
#[task(name = "rshell", prio = 2, stack = 8192, on = cluster(1))]
fn rshell_main(_: usize) {
    fn read_key() -> u8 {
        crate::comm::key_channel().recv()
    }
    fn try_key() -> Option<u8> {
        crate::comm::key_channel().try_recv()
    }
    loop {
        thyra_shell::session("m4> ", read_key, try_key);
        // `exit` on the remote side closes the tunnel: raise the flag
        // the M7's `connect` loop watches, then wait for the next
        // connection's first keystroke.
        if let Some(flag) = crate::comm::shell_eof_flag() {
            unsafe { core::ptr::write_volatile(flag, 1) };
        }
    }
}

thyra_cmd::command!("connect", "shell into the peer core (exit or ctrl-d closes)", |_| {
    if ipc::shared_region().is_none() {
        return kprintln!("no peer core on this target");
    }
    let keys = crate::comm::key_channel();
    let eof = crate::comm::shell_eof_flag();
    if let Some(flag) = eof {
        unsafe { core::ptr::write_volatile(flag, 0) }; // clear stale close
    }
    kprintln!("connected to m4; exit or ctrl-d to close");
    keys.send(b'\r'); // coax the remote prompt out
    loop {
        // Poll both ends: local keystrokes forward, a remote `exit`
        // (the flag) closes the tunnel from the other side.
        if let Some(flag) = eof {
            if unsafe { core::ptr::read_volatile(flag) } != 0 {
                unsafe { core::ptr::write_volatile(flag, 0) };
                return kprintln!("(remote closed the session)");
            }
        }
        match console::stdin_try_read() {
            Some(0x04) => return kprintln!("(detached)"),
            Some(b) => keys.send(b),
            None => sched::sleep_ms(5),
        }
    }
});

thyra_cmd::command!("prime", "prime <n>: ask the worker core", |args| {
    let Ok(n) = args.parse::<u64>() else {
        return kprintln!("usage: prime <n>");
    };
    let (jobs, replies) = channels();
    let t0 = timer::ticks();
    jobs.send(Job { id: 1, n });
    match replies.recv_timeout(200) {
        None => kprintln!("worker did not answer"),
        Some(r) => kprintln!(
            "{n} is {}prime (worker computed in {} ticks, roundtrip {})",
            if r.is_prime { "" } else { "NOT " },
            r.cost_ticks,
            timer::ticks().wrapping_sub(t0),
        ),
    }
});

// ---- cross-core ps ---------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct PsRequest {
    _pad: u8,
}

const PS_NAME_MAX: usize = 24;

#[repr(C)]
#[derive(Clone, Copy)]
struct PsEntry {
    name: [u8; PS_NAME_MAX],
    name_len: u8,
    id: u8,
    state: u8,
    prio: u8,
    base_prio: u8,
    last: u8,
    /// The answering core's measured clock (same value in every entry;
    /// 0 when it cannot measure). Rides along so `lscore`'s probe gets
    /// the number without a second protocol.
    cpu_hz: u32,
    stack_used: u32,
    stack_len: u32,
    run_ticks: u32,
}


type PsReqChan = Channel<PsRequest, 2>;
type PsRespChan = Channel<PsEntry, 16>;

static LOCAL_PSQ: PsReqChan = Channel::new();
static LOCAL_PSR: PsRespChan = Channel::new();

fn ps_channels() -> (&'static PsReqChan, &'static PsRespChan) {
    match ipc::shared_region() {
        // SAFETY: platform-reserved region; this example is the only user.
        Some(base) => unsafe {
            (
                Channel::at(base + crate::comm::PSQ_OFF),
                Channel::at(base + crate::comm::PSR_OFF),
            )
        },
        None => (&LOCAL_PSQ, &LOCAL_PSR),
    }
}

/// The answering core's clock, measured once and cached (a quarter
/// second per measurement; ps queries should stay snappy).
fn measured_cached() -> u32 {
    use core::sync::atomic::{AtomicU32, Ordering};
    static MEASURED: AtomicU32 = AtomicU32::new(0);
    let v = MEASURED.load(Ordering::Relaxed);
    if v != 0 {
        return v;
    }
    let m = thyra_kernel::measure_cpu_hz();
    MEASURED.store(m.max(1), Ordering::Relaxed); // 1 = "measured, got 0"
    m
}

/// Serves this kernel's thread table to the console core.
#[task(name = "sysq", prio = 3, stack = 4096, on = worker_placement())]
fn sysq_main(_: usize) {
    let (psq, psr) = ps_channels();
    // Drop queries that piled up while this kernel was dead; their
    // askers gave up long ago.
    while psq.try_recv().is_some() {}
    loop {
        let _ = psq.recv();
        let cpu_hz = measured_cached();
        let mut entries = [PsEntry {
            name: [0; PS_NAME_MAX],
            name_len: 0,
            id: 0,
            state: 5,
            prio: 0,
            base_prio: 0,
            last: 0,
            cpu_hz,
            stack_used: 0,
            stack_len: 0,
            run_ticks: 0,
        }; 12];
        let mut n = 0;
        sched::threads(|id, name, state, prio, base| {
            let e = &mut entries[n];
            for (i, b) in name.bytes().take(PS_NAME_MAX).enumerate() {
                e.name[i] = b;
                e.name_len = i as u8 + 1;
            }
            e.id = id.index() as u8;
            e.state = state.code() as u8;
            e.prio = prio;
            e.base_prio = base;
            n += 1;
        });
        for e in entries.iter_mut().take(n) {
            let id = sched::ThreadId::from_index(e.id as usize);
            if let Some((used, total)) = sched::stack_usage(id) {
                e.stack_used = used as u32;
                e.stack_len = total as u32;
            }
            e.run_ticks = sched::thread_cpu_ticks(id);
        }
        for i in 0..n {
            entries[i].last = (i == n - 1) as u8;
            psr.send(entries[i]);
        }
    }
}

/// The API's window onto a peer's thread table (`top` renders it).
/// One ps query per refresh, cached briefly: an app polling all 12
/// slots costs one round-trip, not twelve.
struct PeerSnap {
    at_tick: u32,
    reachable: bool,
    present: u16,
    entries: [thyra_api::AbiThreadInfo; 16],
}

static PEER_SNAP: Mutex<PeerSnap> = Mutex::new(PeerSnap {
    at_tick: 0,
    reachable: false,
    present: 0,
    entries: [thyra_api::AbiThreadInfo {
        name: [0; 24],
        name_len: 0,
        state: 5,
        prio: 0,
        base_prio: 0,
        stack_used: 0,
        stack_len: 0,
        run_ticks: 0,
    }; 16],
});

fn peer_snap_refresh(snap: &mut PeerSnap) {
    snap.reachable = false;
    snap.present = 0;
    let _client = PS_CLIENT.lock();
    let (psq, psr) = ps_channels();
    while psr.try_recv().is_some() {}
    if psq.try_send(PsRequest { _pad: 0 }).is_err() {
        return;
    }
    loop {
        let Some(e) = psr.recv_timeout(50) else { return };
        snap.reachable = true;
        let slot = (e.id as usize).min(15);
        let out = &mut snap.entries[slot];
        out.name = [0; 24];
        let n = (e.name_len as usize).min(PS_NAME_MAX).min(24);
        out.name[..n].copy_from_slice(&e.name[..n]);
        out.name_len = n as u32;
        out.state = e.state as u32;
        out.prio = e.prio as u32;
        out.base_prio = e.base_prio as u32;
        out.stack_used = e.stack_used;
        out.stack_len = e.stack_len;
        out.run_ticks = e.run_ticks;
        snap.present |= 1 << slot;
        if e.last != 0 {
            return;
        }
    }
}

fn peer_table_hook(core: u32, slot: u32, out: &mut thyra_api::AbiThreadInfo) -> i32 {
    if ipc::shared_region().is_none() || task::current_core().0 != 0 || core != 1 {
        return -2;
    }
    let mut snap = PEER_SNAP.lock();
    let now = timer::ticks();
    // Slot 0 opens each scan; refresh then, or when the cache went stale.
    if slot == 0 || now.wrapping_sub(snap.at_tick) > 50 {
        peer_snap_refresh(&mut snap);
        snap.at_tick = now;
    }
    if !snap.reachable {
        return -2;
    }
    if slot >= 16 {
        return -1;
    }
    if snap.present & (1 << slot) != 0 {
        *out = snap.entries[slot as usize];
        0
    } else {
        1
    }
}

/// The every-core thread table, plugged into the kernel's `ps`.
fn ps_all() {
    // An image can be both SMP and AMP, and this could only be one of
    // them: the SMP table returned before the peer was ever asked, so
    // giving a board a second scheduled core silently dropped its peer
    // core out of `ps` entirely.
    // Both halves are rendered by the shell's own row printer, so the
    // rows describing this kernel and the rows describing the peer's
    // land in the same columns. They used to disagree about which
    // column came first, which made the table hardest to read exactly
    // where it had the most to say.
    let single = thyra_kernel::sched::core_count() == 1;
    let here = task::current_core().0 as usize;
    thyra_shell::ps_header();
    sched::threads(|id, name, state, prio, base| {
        // On one core every thread of this kernel belongs to it; on
        // several, only a running thread is on one in particular.
        let core = thyra_kernel::sched::thread_core(id).or(single.then_some(here));
        thyra_shell::ps_row(
            core,
            id.index(),
            name,
            state,
            prio,
            base,
            thyra_kernel::sched::stack_usage(id),
        );
    });
    if ipc::shared_region().is_none() || task::current_core().0 != 0 {
        return; // single kernel, or already ON the remote core
    }
    // Where the peer's rows say they are. `cpus!` numbers the clustered
    // cores first and a `solo` peer after them, so the peer kernel's
    // core is the one just past the last core we schedule on. Hardcoded
    // c1 was right only while every AMP board had a single core of its
    // own.
    let peer = thyra_kernel::sched::core_count();
    let _client = PS_CLIENT.lock();
    let (psq, psr) = ps_channels();
    while psr.try_recv().is_some() {}
    if psq.try_send(PsRequest { _pad: 0 }).is_err() {
        return kprintln!("  (peer: query channel not ready)");
    }
    loop {
        match psr.recv_timeout(100) {
            None => return kprintln!("  (peer: no response)"),
            Some(e) => {
                let name = core::str::from_utf8(&e.name[..e.name_len as usize]).unwrap_or("?");
                // The peer runs its own kernel on its own single core,
                // so every thread it reports belongs to that core.
                thyra_shell::ps_row(
                    Some(peer),
                    e.id as usize,
                    name,
                    thyra_api::ThreadState::from_code(e.state as u32),
                    e.prio,
                    e.base_prio,
                    (e.stack_len != 0).then_some((e.stack_used as usize, e.stack_len as usize)),
                );
                if e.last != 0 {
                    return;
                }
            }
        }
    }
}

// ---- peer control ----------------------------------------------------------
// The other half of "all cores under the RTOS": the console core can do
// to a peer what it can do to itself. Server below, clients (`spawn`,
// `kill cN`; `core` is board policy and lives in the bench) further down.

/// Serves control requests on the peer core. Exits immediately on
/// single-kernel systems, where the `peer-kernel` feature also keeps
/// its 6 KiB stack out of the image.
#[cfg(feature = "peer-kernel")]
#[task(name = "ctl", prio = 3, stack = 6144, on = worker_placement())]
fn ctl_main(_: usize) {
    use crate::comm::*;
    let Some((ctlq, ctlr, ctld)) = ctl_channels() else {
        return;
    };
    // Remotely spawned apps deserve working LEDs too, but the LED hook
    // is board-devices (example) territory now, installed by the
    // examples' `install_led_hook` task on every core that has it.
    // Requests queued while this kernel was dead are history, not
    // orders: acting on a stale RESTART would loop the core forever.
    while ctlq.try_recv().is_some() {}
    while ctld.try_recv().is_some() {}
    loop {
        let rq = ctlq.recv();
        if rq.version != CTL_VERSION {
            ctlr.send(CtlReply { op: rq.op, status: ST_ERR, value: 0 });
            continue;
        }
        match rq.op {
            OP_RESTART => {
                kprintln!("ctl: restart requested by peer");
                ctlr.send(CtlReply { op: rq.op, status: ST_OK, value: 0 });
                sched::sleep_ms(100); // let the reply and the log line land
                thyra_kernel::reboot();
            }
            OP_KILL => {
                // The peer's argument is untrusted; from_index clamps,
                // which would retarget an out-of-range id.
                let r = if (rq.arg as usize) < thyra_kernel::sched::MAX_THREADS {
                    sched::kill(sched::ThreadId::from_index(rq.arg as usize))
                } else {
                    Err("no such thread")
                };
                ctlr.send(CtlReply {
                    op: rq.op,
                    status: if r.is_ok() { ST_OK } else { ST_ERR },
                    value: 0,
                });
            }
            OP_SPAWN => {
                let reply = ctl_spawn(ctld);
                ctlr.send(reply);
            }
            _ => ctlr.send(CtlReply { op: rq.op, status: ST_ERR, value: 0 }),
        }
    }
}

/// Receive a name chunk plus payload chunks and hand them to this
/// kernel's app loader: the disk-loading path with the bytes arriving
/// over shared memory instead of FAT.
#[cfg(feature = "peer-kernel")]
fn ctl_spawn(ctld: &'static crate::comm::CtlDataChan) -> crate::comm::CtlReply {
    use crate::comm::*;
    let fail = CtlReply { op: OP_SPAWN, status: ST_ERR, value: 0 };
    let Some(first) = ctld.recv_timeout(200) else {
        return fail;
    };
    let mut name_buf = [0u8; 16];
    let name_len = (first.len as usize).min(name_buf.len());
    name_buf[..name_len].copy_from_slice(&first.data[..name_len]);
    let name = core::str::from_utf8(&name_buf[..name_len]).unwrap_or("rapp");

    let mut ld = thyra_kernel::loader::Loader::new();
    let mut ferr = None;
    loop {
        let Some(chunk) = ctld.recv_timeout(200) else {
            kprintln!("ctl: spawn stream stalled");
            return fail;
        };
        if ferr.is_none() {
            if let Err(e) = ld.feed(&chunk.data[..chunk.len as usize]) {
                ferr = Some(e); // keep draining so the sender never wedges
            }
        }
        if chunk.last != 0 {
            break;
        }
    }
    if let Some(e) = ferr {
        kprintln!("ctl: spawn rejected ({e:?})");
        return fail;
    }
    match ld.finish(name, 2) {
        Ok(tid) => {
            kprintln!("ctl: '{name}' running as thread {}", tid.index());
            CtlReply { op: OP_SPAWN, status: ST_OK, value: tid.index() as u32 }
        }
        Err(e) => {
            kprintln!("ctl: spawn failed ({e:?})");
            fail
        }
    }
}

/// Send one request and wait for its reply.
pub fn ctl_ask(op: u8, arg: u32) -> Option<crate::comm::CtlReply> {
    use crate::comm::*;
    let (ctlq, ctlr, _) = ctl_channels()?;
    while ctlr.try_recv().is_some() {}
    ctlq.try_send(CtlRequest { version: CTL_VERSION, op, arg }).ok()?;
    ctlr.recv_timeout(300)
}

thyra_cmd::command!("spawn", "spawn <path>: run a loadable app on the peer core", |args| {
    use crate::comm::*;
    let word = args.trim();
    if word.is_empty() {
        return kprintln!("usage: spawn <path> (a program in /bin, or on a volume under /mnt)");
    }
    let Some((ctlq, ctlr, ctld)) = ctl_channels() else {
        return kprintln!("no peer core on this target");
    };
    let Some(resolved) = resolve(word) else {
        return kprintln!("{word}: no such path");
    };
    let path = resolved.as_str();
    let name_full = path.rsplit('/').next().unwrap_or("rapp");
    let name = name_full.split('.').next().unwrap_or(name_full);

    while ctlr.try_recv().is_some() {}
    if ctlq
        .try_send(CtlRequest { version: CTL_VERSION, op: OP_SPAWN, arg: 0 })
        .is_err()
    {
        return kprintln!("peer control channel not ready");
    }
    // Name first, then the file, chunked. Backpressure comes from the
    // channel, but bounded: a peer that stops consuming must never
    // wedge this shell (learned on silicon, the hard way).
    fn push(ctld: &crate::comm::CtlDataChan, mut d: CtlData) -> bool {
        for _ in 0..300 {
            match ctld.try_send(d) {
                Ok(()) => return true,
                Err(back) => d = back,
            }
            sched::sleep(1);
        }
        false
    }
    let mut d = CtlData { len: 0, last: 0, data: [0; CTL_CHUNK] };
    let nb = name.as_bytes();
    d.len = nb.len().min(CTL_CHUNK) as u8;
    d.data[..d.len as usize].copy_from_slice(&nb[..d.len as usize]);
    if !push(ctld, d) {
        return kprintln!("peer is not consuming (is c1 running?)");
    }
    let mut stalled = false;
    let streamed = with_volume(path, |vol, inner| {
        vol.read_with(inner, |chunk| {
            for part in chunk.chunks(CTL_CHUNK) {
                let mut d = CtlData { len: part.len() as u8, last: 0, data: [0; CTL_CHUNK] };
                d.data[..part.len()].copy_from_slice(part);
                if !push(ctld, d) {
                    stalled = true;
                    return false;
                }
            }
            true
        })
    });
    if stalled {
        return kprintln!("peer stopped consuming mid-transfer");
    }
    match streamed {
        Err(msg) => return kprintln!("{word}: {msg}"),
        Ok(Err(e)) => return kprintln!("{word}: {e:?}"),
        Ok(Ok(_)) => {}
    }
    if !push(ctld, CtlData { len: 0, last: 1, data: [0; CTL_CHUNK] }) {
        return kprintln!("peer stopped consuming mid-transfer");
    }
    match ctlr.recv_timeout(500) {
        Some(r) if r.status == ST_OK => {
            kprintln!("{name} running on the peer as thread {} (its psall row)", r.value)
        }
        Some(_) => kprintln!("peer rejected {name} (its console has the reason)"),
        None => kprintln!("peer did not answer"),
    }
});

/// Peer-kill transport for the kernel's `kill cN <id>` form.
fn peer_kill(_core: u8, id: u32) -> bool {
    matches!(ctl_ask(crate::comm::OP_KILL, id), Some(r) if r.status == crate::comm::ST_OK)
}

