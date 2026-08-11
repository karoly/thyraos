//! The kernel shell (feature `thyra-kernel/shell`) plus this example's
//! value-added commands: the cross-core `ps` view, `prime` computed by the
//! worker core, and the STM32H7 driver test bench (`temp`, `now`,
//! `i2cscan`, `crc`, `dmatest`).
//!
//! Everything registers through `thyra_kernel::command!`, the same
//! pattern your application uses to add its own commands.

use thyra_kernel::prelude::*;

use crate::comm::{channels, is_prime, worker_placement, Job, Reply};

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
    thyra_kernel::shell::set_peer_probe(probe_peer);
    // Apps see peer thread tables through the same query protocol.
    thyra_kernel::api::set_peer_table_hook(peer_table_hook);
    // `ps` shows every reachable core; `kill cN <id>` reaches peers.
    thyra_kernel::shell::set_ps_all(ps_all);
    thyra_kernel::shell::set_peer_kill(peer_kill);
}

/// The ps channels are one producer/consumer pair, but their client
/// side now has several possible callers (shell commands, and the API
/// peer-table hook running in an app's thread): one lock serializes
/// them so request/reply pairing stays intact.
static PS_CLIENT: thyra_kernel::sync::Mutex<()> = thyra_kernel::sync::Mutex::new(());

/// Ask the peer for its thread table and report only whether it
/// answered: `lscore`'s evidence, gathered the way `ps` gathers its
/// rows. Only the console core owns the query direction.
fn probe_peer(_core: u8) -> Option<thyra_kernel::shell::PeerState> {
    use thyra_kernel::shell::PeerState;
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
/// only on AMP parts, so single-kernel boards simply never spawn it.
#[task(name = "rshell", prio = 2, stack = 8192, on = cluster(1))]
fn rshell_main(_: usize) {
    fn read_key() -> u8 {
        crate::comm::key_channel().recv()
    }
    fn try_key() -> Option<u8> {
        crate::comm::key_channel().try_recv()
    }
    loop {
        thyra_kernel::shell::session("m4> ", read_key, try_key);
        // `exit` on the remote side closes the tunnel: raise the flag
        // the M7's `connect` loop watches, then wait for the next
        // connection's first keystroke.
        if let Some(flag) = crate::comm::shell_eof_flag() {
            unsafe { core::ptr::write_volatile(flag, 1) };
        }
    }
}

thyra_kernel::command!("connect", "shell into the peer core (exit or ctrl-d closes)", |_| {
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

thyra_kernel::command!("prime", "prime <n>: ask the worker core", |args| {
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

const STATE_NAMES: [&str; 6] = ["ready", "running", "sleeping", "blocked", "exited", "?"];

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
            e.state = STATE_NAMES.iter().position(|s| *s == state).unwrap_or(5) as u8;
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
    // On an SMP image the interesting column is which core each thread
    // is on, not which kernel instance is answering.
    if thyra_kernel::sched::core_count() > 1 {
        kprintln!("  id name                 state     prio  core");
        sched::threads(|id, name, state, prio, base| {
            let core = match thyra_kernel::sched::thread_core(id) {
                Some(c) => c as i32,
                None => -1,
            };
            if core >= 0 {
                kprintln!("  {:>2} {name:<20} {state:<9} {prio} (base {base})  c{core}", id.index());
            } else {
                kprintln!("  {:>2} {name:<20} {state:<9} {prio} (base {base})  -", id.index());
            }
        });
        return;
    }
    kprintln!("  core id name                 state     prio  stack");
    let here = task::current_core();
    sched::threads(|id, name, state, prio, base| {
        // High-water mark: how deep this stack has EVER been.
        let (used, total) = thyra_kernel::sched::stack_usage(id).unwrap_or((0, 0));
        kprintln!(
            "  c{here}  {:>2} {name:<20} {state:<9} {prio} (base {base})  {used}/{total}",
            id.index()
        );
    });
    if ipc::shared_region().is_none() || task::current_core().0 != 0 {
        return; // single kernel, or already ON the remote core
    }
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
                kprintln!(
                    "  c1  {:>2} {name:<20} {:<9} {} (base {})",
                    e.id,
                    STATE_NAMES[(e.state as usize).min(5)],
                    e.prio,
                    e.base_prio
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
/// single-kernel systems, freeing its slot.
#[task(name = "ctl", prio = 3, stack = 6144, on = worker_placement())]
fn ctl_main(_: usize) {
    use crate::comm::*;
    let Some((ctlq, ctlr, ctld)) = ctl_channels() else {
        return;
    };
    // Remotely spawned apps deserve working LEDs too: on the peer this
    // is the counterpart of devreg's registration on the console core.
    // Claims are per-image, so both cores can reach the same physical
    // LED; arbitration across cores is future device-federation work.
    #[cfg(feature = "board-devices")]
    thyra_kernel::api::set_led_hook(crate::board_cmds::led_hook);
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
fn ctl_ask(op: u8, arg: u32) -> Option<crate::comm::CtlReply> {
    use crate::comm::*;
    let (ctlq, ctlr, _) = ctl_channels()?;
    while ctlr.try_recv().is_some() {}
    ctlq.try_send(CtlRequest { version: CTL_VERSION, op, arg }).ok()?;
    ctlr.recv_timeout(300)
}

thyra_kernel::command!("spawn", "spawn <path>: run a loadable app on the peer core", |args| {
    use crate::comm::*;
    let word = args.trim();
    if word.is_empty() {
        return kprintln!("usage: spawn /mnt/<vol>/<app>");
    }
    let Some((ctlq, ctlr, ctld)) = ctl_channels() else {
        return kprintln!("no peer core on this target");
    };
    let Some(resolved) = resolve(word) else {
        return kprintln!("{word}: no such path");
    };
    let path = resolved.as_str();
    if !path.starts_with("/mnt/") {
        return kprintln!("{word}: apps load from /mnt");
    }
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

// ---- device tree (firmware-passed FDT) -------------------------------------

thyra_kernel::command!("peek", "peek <hexaddr> [words]: read memory (faults kill the shell)", |args| {
    let mut it = args.trim().split_whitespace();
    let addr = it
        .next()
        .and_then(|s| usize::from_str_radix(s.trim_start_matches("0x"), 16).ok());
    let Some(a) = addr else {
        return kprintln!("usage: peek <hexaddr> [words]");
    };
    let n: usize = it.next().and_then(|s| s.parse().ok()).unwrap_or(1).min(64);
    for i in 0..n {
        let addr = a + 4 * i;
        let v = unsafe { core::ptr::read_volatile(addr as *const u32) };
        kprintln!("  {addr:#010x}: {v:08x}");
    }
});

thyra_kernel::command!("poke", "poke <hexaddr> <hexval>: write one word (no seatbelt)", |args| {
    let mut it = args.trim().split_whitespace();
    let addr = it
        .next()
        .and_then(|s| usize::from_str_radix(s.trim_start_matches("0x"), 16).ok());
    let val = it
        .next()
        .and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok());
    let (Some(a), Some(v)) = (addr, val) else {
        return kprintln!("usage: poke <hexaddr> <hexval>");
    };
    unsafe { core::ptr::write_volatile(a as *mut u32, v) };
    let back = unsafe { core::ptr::read_volatile(a as *const u32) };
    kprintln!("  {a:#010x} <- {v:08x} (reads back {back:08x})");
});

thyra_kernel::command!("dt", "dt [ls|cat <path>]: the firmware-passed device tree", |args| {
    let Some(addr) = thyra_kernel::dtb_addr() else {
        return kprintln!("no device tree was passed to this kernel");
    };
    // SAFETY: the address came from the boot register; from_addr
    // validates the header before trusting any of it.
    let fdt = match unsafe { thyra_fdt::Fdt::from_addr(addr) } {
        Err(e) => return kprintln!("dtb at {addr:#x}: parse failed ({e:?})"),
        Ok(f) => f,
    };
    let mut w = args.split_whitespace();
    let r = match (w.next(), w.next()) {
        (None, _) => dt_info(&fdt, addr),
        (Some("ls"), path) => dt_ls(&fdt, path.unwrap_or("/")),
        (Some("cat"), Some(path)) => dt_cat(&fdt, path),
        _ => {
            kprintln!("usage: dt | dt ls [path] | dt cat <path>");
            Ok(())
        }
    };
    if let Err(e) = r {
        kprintln!("dt: malformed tree ({e:?})");
    }
});

fn dt_info(fdt: &thyra_fdt::Fdt, addr: usize) -> Result<(), thyra_fdt::FdtError> {
    let root = fdt.root()?;
    let mut nodes = 0;
    fdt.walk(|_, _| {
        nodes += 1;
        true
    })?;
    kprintln!("dtb at {addr:#x}, {} bytes, {nodes} nodes", fdt.total_size());
    if let Some(c) = root.prop_str("compatible")? {
        kprintln!("root compatible: {c}");
    }
    if let Some(m) = root.prop_str("model")? {
        kprintln!("model: {m}");
    }
    Ok(())
}

fn dt_ls(fdt: &thyra_fdt::Fdt, path: &str) -> Result<(), thyra_fdt::FdtError> {
    let Some(node) = fdt.find(path)? else {
        return Ok(kprintln!("dt: no node '{path}'"));
    };
    let mut children = node.children();
    while let Some(c) = children.next()? {
        kprintln!("  {}/", c.name());
    }
    let mut props = node.properties();
    while let Some(p) = props.next()? {
        kprintln!("  {} ({} bytes)", p.name, p.data.len());
    }
    Ok(())
}

fn dt_cat(fdt: &thyra_fdt::Fdt, path: &str) -> Result<(), thyra_fdt::FdtError> {
    if let Some(node) = fdt.find(path)? {
        let mut props = node.properties();
        while let Some(p) = props.next()? {
            kprint!("  {} = ", p.name);
            print_prop(p.data);
            kprintln!("");
        }
        return Ok(());
    }
    // Not a node; `ls` lists properties as entries, so catting one
    // must work too: try the last component as a property of the
    // parent node.
    if let Some((parent, name)) = path.rsplit_once('/') {
        let parent = if parent.is_empty() { "/" } else { parent };
        if let Some(node) = fdt.find(parent)? {
            if let Some(data) = node.prop(name)? {
                kprint!("{name} = ");
                print_prop(data);
                kprintln!("");
                return Ok(());
            }
        }
    }
    Ok(kprintln!("dt: no node or property '{path}'"))
}

/// Render a property the way dtc would: empty, string list, u32 cells,
/// or raw hex as a last resort.
fn print_prop(data: &[u8]) {
    if data.is_empty() {
        return kprint!("true");
    }
    let stringy = *data.last().unwrap() == 0
        && data[..data.len() - 1]
            .split(|&b| b == 0)
            .all(|s| !s.is_empty() && s.iter().all(|&b| (0x20..0x7F).contains(&b)));
    if stringy {
        for (i, s) in data[..data.len() - 1].split(|&b| b == 0).enumerate() {
            let s = core::str::from_utf8(s).unwrap_or("?");
            kprint!("{}\"{s}\"", if i > 0 { ", " } else { "" });
        }
        return;
    }
    if data.len() % 4 == 0 && data.len() <= 64 {
        kprint!("<");
        for (i, c) in data.chunks_exact(4).enumerate() {
            let v = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
            kprint!("{}{v:#x}", if i > 0 { " " } else { "" });
        }
        return kprint!(">");
    }
    kprint!("[{} bytes]", data.len());
}

// ---- loadable applications --------------------------------------------------
//
// hello is a SEPARATE crate (examples/hello-app), linked only against
// thyra-api, converted by xtask into the relocatable TAP2 format and
// embedded here so every target can prove the loader; the DISCO's
// mkfs additionally bakes it into the FAT volume so `run` can load it
// from disk, the full story.

static HELLO_TAPP: &[u8] = include_bytes!(env!("THYRA_TAPP"));
static TOP_TAPP: &[u8] = include_bytes!(env!("THYRA_TAPP_TOP"));

/// The image's built-in files, served read-only under `/rom`: how a
/// freshly formatted volume gets its first content (`cp /rom/hello
/// /mnt/...`) now that mkfs formats and nothing more.
static ROM_FILES: &[(&str, &[u8])] = &[("hello", HELLO_TAPP), ("top", TOP_TAPP)];

fn rom_file(path: &str) -> Option<&'static [u8]> {
    let name = path.strip_prefix("/rom/")?;
    ROM_FILES.iter().find(|(n, _)| *n == name).map(|(_, d)| *d)
}


/// The command fallback: an unrecognized word is looked up on the
/// mounted volumes and, if it is a TAP2 app image, executed: programs on
/// disk ARE commands. Foreground by default (the app owns the console
/// until it exits); a trailing `&` backgrounds it. Paths resolve
/// against the working directory, so `cd /mnt/emmc0` then `top` works.
fn exec_fallback(line: &str) -> bool {
    let line = line.trim();
    let (word, background) = match line.strip_suffix('&') {
        Some(p) => (p.trim_end(), true),
        None => (line, false),
    };
    if word.is_empty() || word.contains(' ') {
        return false; // apps take no arguments yet
    }
    // A bare word means "a file in the CURRENT directory", nothing
    // else: no search path, no surprises. Anything with a '/' is an
    // explicit path and gets its errors reported instead of
    // "unknown command".
    let explicit = word.contains('/');
    let Some(resolved) = resolve(word) else { return false };
    let path = resolved.as_str();
    if let Some(data) = rom_file(path) {
        // A built-in app runs straight from the image, no volume needed.
        let mut ld = thyra_kernel::loader::Loader::new();
        let name_full = path.rsplit('/').next().unwrap_or("app");
        if let Err(e) = ld.feed(data) {
            kprintln!("{word}: not runnable ({e:?})");
            return true;
        }
        let daemon = ld.is_daemon();
        return match ld.finish(name_full, 2) {
            Ok(tid) => {
                if daemon || background {
                    sched::sleep_ms(200);
                    kprintln!("{name_full}: running in the background, thread {}", tid.index());
                } else {
                    sched::join(tid);
                    thyra_kernel::loader::reap();
                }
                true
            }
            Err(e) => {
                kprintln!("{word}: {e:?}");
                true
            }
        };
    }
    if !path.starts_with("/mnt/") {
        return false;
    }
    if !explicit {
        // The word resolved through the cwd; only run it if the cwd
        // actually is a volume directory (i.e. the file sits beside
        // the user, not somewhere a stale cwd points).
        let cwd_ok = CWD.lock().as_str().starts_with("/mnt/");
        if !cwd_ok {
            return false;
        }
    }
    let name_full = path.rsplit('/').next().unwrap_or("app");
    let name = name_full.split('.').next().unwrap_or(name_full);
    let mut ld = thyra_kernel::loader::Loader::new();
    let mut ferr = None;
    let streamed = with_volume(path, |vol, inner| {
        vol.read_with(inner, |chunk| match ld.feed(chunk) {
            Ok(()) => true,
            Err(e) => {
                ferr = Some(e);
                false
            }
        })
    });
    match (streamed, ferr) {
        (Err(msg), _) => {
            if explicit {
                kprintln!("{word}: {msg}");
            }
            explicit
        }
        (Ok(Err(fs_err)), _) => {
            if explicit {
                kprintln!("{word}: {fs_err:?}");
            }
            explicit
        }
        (_, Some(e)) => {
            kprintln!("{word}: not runnable ({e:?})");
            true
        }
        (Ok(Ok(_)), None) => {
            // Daemons (self-declared in the header) never hold the
            // console; interactive apps do, unless '&' backgrounds.
            let daemon = ld.is_daemon();
            match ld.finish(name, 2) {
                Ok(tid) => {
                    if daemon || background {
                        // Let the app's start-up output land first, so
                        // the prompt returns AFTER it instead of being
                        // buried under it.
                        sched::sleep_ms(200);
                        kprintln!("{name}: running in the background, thread {}", tid.index());
                    } else {
                        sched::join(tid);
                        thyra_kernel::loader::reap();
                    }
                    true
                }
                Err(e) => {
                    kprintln!("{word}: load failed ({e:?})");
                    true
                }
            }
        }
    }
}

// ---- the ABI-table proof app ------------------------------------------------
//
// This function is "an application": it calls NOTHING from
// thyra_kernel. Every service goes through the ABI table it receives,
// via thyra-api's safe wrappers, across a real extern "C" boundary:
// exactly how a disk-loaded app will run once the loader exists. Only
// the `app` command below (the stand-in loader) touches the kernel.

extern "C" fn app_main(raw: *const thyra_api::ThyraApi) {
    // SAFETY: the pointer is the kernel's live table.
    let Ok(api) = (unsafe { thyra_api::Api::from_raw(raw) }) else {
        return;
    };
    api.print("app: hello from behind the ABI table\n");

    let t0 = api.ticks();
    api.sleep_ms(30);
    let slept = api.ticks().wrapping_sub(t0);
    let mut ok = (3..=6).contains(&slept);

    match (api.sem_create(1), api.evt_create(0)) {
        (Ok(sem), Ok(evt)) => {
            ok &= sem.acquire().is_ok();
            ok &= sem.release().is_ok();
            ok &= evt.set(0b110).is_ok();
            ok &= evt.wait(0b010, false, true, 10) == Ok(0b010);
            ok &= matches!(
                evt.wait(0b1000, false, false, 3),
                Err(thyra_api::ApiError::Timeout)
            );
            ok &= sem.destroy().is_ok();
            ok &= evt.destroy().is_ok();
        }
        _ => ok = false,
    }
    api.print(if ok {
        "app: sleep timing, semaphore, events, handle recycling: PASS\n"
    } else {
        "app: FAIL\n"
    });
}

thyra_kernel::command!("app", "run the built-in ABI-table proof app", |_| {
    // The stand-in loader: hand the entry point the table, nothing else.
    let entry: thyra_api::AppEntry = app_main;
    entry(thyra_kernel::api::table());
});

// ---- kernel-primitive self-tests -------------------------------------------
//
// Each new primitive proves itself here, portably (QEMU and silicon
// alike). Software-timer callbacks act as "the other context": they
// run in the timer service task, so cross-context signalling is real.

static PT_FLAGS: EventFlags = EventFlags::new(0);
static PT_RING: ByteRing<64> = ByteRing::new();
static PT_QUEUE: Queue<u32, 4> = Queue::new();
static PT_POOL: Pool<32, 4> = Pool::new();

mod ptest_cbs {
    use super::*;
    use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    pub static FIRED_AT: AtomicU32 = AtomicU32::new(0);
    pub static CANCELLED_FIRED: AtomicU32 = AtomicU32::new(0);
    pub static NOTIFY_TARGET: AtomicUsize = AtomicUsize::new(usize::MAX);

    pub fn record_fire() {
        FIRED_AT.store(timer::ticks() | 1, Ordering::Release);
    }

    pub fn record_cancelled() {
        CANCELLED_FIRED.store(1, Ordering::Release);
    }

    pub fn set_flags() {
        PT_FLAGS.set(0b101);
    }

    pub fn feed_ring() {
        let _ = PT_RING.write(b"ping");
    }

    pub fn feed_queue_a() {
        let _ = PT_QUEUE.try_send(0xA);
    }

    pub fn feed_queue_b() {
        let _ = PT_QUEUE.try_send(0xB);
    }

    pub fn do_notify() {
        let t = NOTIFY_TARGET.load(Ordering::Acquire);
        if t != usize::MAX {
            sched::notify(sched::ThreadId::from_index(t), 0x5);
        }
    }
}

thyra_kernel::command!("ptest", "self-test the kernel primitives (timers, events, ring, queue, pool, notify)", |_| {
    use core::sync::atomic::Ordering;
    use ptest_cbs::*;

    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut check = |name: &str, ok: bool| {
        kprintln!("  {name:<26} {}", if ok { "PASS" } else { "FAIL" });
        if ok { pass += 1 } else { fail += 1 }
    };

    // Software timers: a one-shot fires close to its deadline...
    FIRED_AT.store(0, Ordering::Release);
    let t0 = timer::ticks();
    let armed = swtimer::after(10, record_fire).is_some();
    sched::sleep(20);
    let fired = FIRED_AT.load(Ordering::Acquire);
    let delta = (fired & !1).wrapping_sub(t0);
    check("swtimer one-shot", armed && fired != 0 && (8..=14).contains(&delta));
    // ...and a cancelled one never does.
    CANCELLED_FIRED.store(0, Ordering::Release);
    let id = swtimer::after(10, record_cancelled);
    let cancelled = id.map(swtimer::cancel).unwrap_or(false);
    sched::sleep(20);
    check("swtimer cancel", cancelled && CANCELLED_FIRED.load(Ordering::Acquire) == 0);
    // Periodic: at least 3 fires in ~35 ticks of a 10-tick period.
    FIRED_AT.store(0, Ordering::Release);
    static PERIOD_COUNT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
    fn count_fire() {
        PERIOD_COUNT.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
    }
    PERIOD_COUNT.store(0, Ordering::Release);
    let id = swtimer::every(10, count_fire);
    sched::sleep(36);
    let fired = PERIOD_COUNT.load(Ordering::Acquire);
    if let Some(id) = id {
        swtimer::cancel(id);
    }
    check("swtimer periodic", id.is_some() && (3..=4).contains(&fired));

    // Event flags: the timer sets bits while we block on them.
    PT_FLAGS.clear(0xFFFF_FFFF);
    let t0 = timer::ticks();
    swtimer::after(5, set_flags);
    let got = PT_FLAGS.wait_timeout(0b100, false, true, 50);
    let waited = timer::ticks().wrapping_sub(t0);
    check("eventflags wake", got == Some(0b100) && waited >= 4);
    check("eventflags clear", PT_FLAGS.get() == 0b001); // bit 0 stayed
    check("eventflags all-mode", PT_FLAGS.wait_timeout(0b011, true, false, 5).is_none());

    // Byte ring: blocking read woken by the timer's write...
    let mut buf = [0u8; 16];
    swtimer::after(5, feed_ring);
    let n = PT_RING.read_timeout(&mut buf, 50);
    check("ring wake+data", n == 4 && &buf[..4] == b"ping");
    // ...and overflow drops instead of corrupting.
    let big = [0x55u8; 100];
    let wrote = PT_RING.write(&big);
    let mut drain = [0u8; 100];
    let drained = PT_RING.read(&mut drain);
    check("ring capacity", wrote == 64 && drained == 64 && drain[..64].iter().all(|&b| b == 0x55));

    // Queue: FIFO order, capacity, two producers from timer context.
    while PT_QUEUE.try_recv().is_some() {}
    for v in [1u32, 2, 3, 4] {
        let _ = PT_QUEUE.try_send(v);
    }
    let overflow = PT_QUEUE.try_send(5).is_err();
    let fifo = PT_QUEUE.try_recv() == Some(1) && PT_QUEUE.try_recv() == Some(2);
    check("queue fifo+capacity", overflow && fifo);
    while PT_QUEUE.try_recv().is_some() {}
    swtimer::after(3, feed_queue_a);
    swtimer::after(6, feed_queue_b);
    let a = PT_QUEUE.recv_timeout(50);
    let b = PT_QUEUE.recv_timeout(50);
    check("queue two producers", a == Some(0xA) && b == Some(0xB));
    check("queue timeout", PT_QUEUE.recv_timeout(3).is_none());

    // Pool: exhaustion, isolation, reuse via drop.
    {
        let mut blocks = [PT_POOL.try_alloc(), PT_POOL.try_alloc(), PT_POOL.try_alloc(), PT_POOL.try_alloc()];
        let all = blocks.iter().all(|b| b.is_some());
        let exhausted = PT_POOL.try_alloc().is_none();
        for (i, b) in blocks.iter_mut().enumerate() {
            if let Some(b) = b {
                b[0] = i as u8 ^ 0xA5;
            }
        }
        let intact = blocks
            .iter()
            .enumerate()
            .all(|(i, b)| b.as_ref().map(|b| b[0] == i as u8 ^ 0xA5).unwrap_or(false));
        check("pool exhaust+isolate", all && exhausted && intact);
        blocks[2] = None; // drop one block
        let reused = PT_POOL.try_alloc(); // hold it, or Drop frees it again
        check("pool reuse after free", reused.is_some() && PT_POOL.free_count() == 0);
    }
    check("pool all freed", PT_POOL.free_count() == 4);

    // Task notifications: the timer pokes this very thread.
    NOTIFY_TARGET.store(sched::current().index(), Ordering::Release);
    let _ = sched::try_take_notify();
    swtimer::after(5, do_notify);
    let bits = sched::wait_notify_timeout(50);
    check("notify wake+clear", bits == Some(0x5) && sched::try_take_notify() == 0);
    check("notify timeout", sched::wait_notify_timeout(3).is_none());

    kprintln!("ptest: {pass} passed, {fail} failed");
});

// ---- the path tree: /dev, /dt, /mnt ----------------------------------------
//
// One namespace over the three layers: /dev is the device registry
// (what came up), /dt the device tree (what exists, firmware-passed
// or embedded, same view), /mnt the mounted volumes. `ls`, `cat` and
// `fsum` dispatch on the first path component; boards contribute by
// registering devices, nothing here names a driver.

/// A registry block device as a `thyra-fs` disk.
#[derive(Clone, Copy)]
struct RegistryDisk(&'static thyra_kernel::dev::BlockOps);

impl thyra_hal::BlockDevice for RegistryDisk {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
        (self.0.read)(lba, buf)
    }
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
        (self.0.write)(lba, buf)
    }
}

struct MountEntry {
    name: [u8; 12],
    name_len: usize,
    vol: thyra_fs::Volume<RegistryDisk>,
}

impl MountEntry {
    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }
}

static MOUNT_TABLE: Mutex<[Option<MountEntry>; 2]> = Mutex::new([None, None]);

/// Drop every mount (mkfs calls this: a stale mount would read the
/// old world). Unused on boards without a formatter, hence the allow.
#[allow(dead_code)]
fn unmount_all() {
    *MOUNT_TABLE.lock() = [None, None];
}

/// Split "/mnt/<name>/rest" and run `f` on that mounted volume.
fn with_volume<R>(
    path: &str,
    f: impl FnOnce(&mut thyra_fs::Volume<RegistryDisk>, &str) -> R,
) -> Result<R, &'static str> {
    let rest = path.strip_prefix("/mnt/").ok_or("not under /mnt")?;
    let (name, inner) = match rest.split_once('/') {
        Some((n, i)) => (n, i),
        None => (rest, ""),
    };
    let mut table = MOUNT_TABLE.lock();
    let entry = table
        .iter_mut()
        .flatten()
        .find(|e| e.name() == name)
        .ok_or("no such mount (try `mount`)")?;
    Ok(f(&mut entry.vol, inner))
}

fn fdt() -> Option<thyra_fdt::Fdt<'static>> {
    // SAFETY: the address came from the boot register or the embedded
    // blob; from_addr validates the header before trusting any of it.
    thyra_kernel::dtb_addr().and_then(|a| unsafe { thyra_fdt::Fdt::from_addr(a) }.ok())
}

// ---- the working directory --------------------------------------------------

const PATH_MAX: usize = 96;

struct Cwd {
    buf: [u8; PATH_MAX],
    len: usize,
}

impl Cwd {
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("/")
    }
}

/// One per image: the console shell and the M4's remote shell live in
/// different images, so each gets its own.
static CWD: Mutex<Cwd> = Mutex::new(Cwd { buf: [b'/'; PATH_MAX], len: 1 });

/// Join `arg` onto the cwd (unless absolute) and normalize `.`, `..`
/// and duplicate slashes. Invariant: starts with '/', no trailing
/// slash except the root itself.
fn resolve(arg: &str) -> Option<Cwd> {
    let mut out = Cwd { buf: [0; PATH_MAX], len: 0 };
    if arg.starts_with('/') {
        out.buf[0] = b'/';
        out.len = 1;
    } else {
        let cwd = CWD.lock();
        out.buf[..cwd.len].copy_from_slice(&cwd.buf[..cwd.len]);
        out.len = cwd.len;
    }
    for comp in arg.split('/').filter(|c| !c.is_empty() && *c != ".") {
        if comp == ".." {
            while out.len > 1 && out.buf[out.len - 1] != b'/' {
                out.len -= 1;
            }
            if out.len > 1 {
                out.len -= 1; // drop the separator too, unless at root
            }
        } else {
            if out.len > 1 {
                if out.len + 1 > PATH_MAX {
                    return None;
                }
                out.buf[out.len] = b'/';
                out.len += 1;
            }
            if out.len + comp.len() > PATH_MAX {
                return None;
            }
            out.buf[out.len..out.len + comp.len()].copy_from_slice(comp.as_bytes());
            out.len += comp.len();
        }
    }
    Some(out)
}

/// Is `path` something one can stand in? (The namespace roots, a tree
/// node, a mounted volume's directory.)
fn check_dir(path: &str) -> Result<(), &'static str> {
    match path {
        "/" | "/dev" | "/dt" | "/mnt" | "/rom" => Ok(()),
        p if p.starts_with("/rom/") => Err("not a directory"),
        p if p.starts_with("/dev/") => Err("not a directory"),
        p if p.starts_with("/dt/") => {
            let fdt = fdt().ok_or("no device tree on this kernel")?;
            match fdt.find(&p["/dt".len()..]) {
                Ok(Some(_)) => Ok(()),
                Ok(None) => Err("no such node"),
                Err(_) => Err("malformed tree"),
            }
        }
        p if p.starts_with("/mnt/") => {
            match with_volume(p, |vol, inner| vol.list(inner, |_| ())) {
                Err(msg) => Err(msg),
                Ok(Err(thyra_fs::FsError::NotADirectory)) => Err("not a directory"),
                Ok(Err(thyra_fs::FsError::NotFound)) => Err("no such directory"),
                Ok(Err(_)) => Err("volume error"),
                Ok(Ok(())) => Ok(()),
            }
        }
        _ => Err("no such path"),
    }
}

thyra_kernel::command!("cd", "cd [path]: change directory (.. and relative paths work)", |args| {
    let target = args.trim();
    let resolved = match resolve(if target.is_empty() { "/" } else { target }) {
        Some(r) => r,
        None => return kprintln!("cd: path too long"),
    };
    match check_dir(resolved.as_str()) {
        Err(msg) => kprintln!("cd: {}: {msg}", resolved.as_str()),
        Ok(()) => *CWD.lock() = resolved,
    }
});

thyra_kernel::command!("pwd", "print the working directory", |_| {
    kprintln!("{}", CWD.lock().as_str());
});

// ---- tab completion over the tree -------------------------------------------

/// Argument completion. Commands whose argument is a NAME (a device,
/// a mount) complete from the relevant registry; every other argument
/// completes as a path, whatever the command: the shell cannot know
/// each command's grammar, but "an argument is usually a path" is the
/// Unix default and costs nothing when wrong (no candidates, no
/// completion). Candidates replace the word as typed, so relative
/// paths stay relative.
fn path_complete(line: &str, word: &str, emit: &mut dyn FnMut(&str)) {
    match line.split_whitespace().next().unwrap_or("") {
        "mount" | "mkfs" => thyra_kernel::dev::for_each(|d| {
            if d.name.starts_with(word) {
                emit(d.name);
            }
        }),
        "umount" => {
            for e in MOUNT_TABLE.lock().iter().flatten() {
                if e.name().starts_with(word) {
                    emit(e.name());
                }
            }
        }
        cmd => complete_path(cmd, word, emit),
    }
}

fn complete_path(cmd: &str, word: &str, emit: &mut dyn FnMut(&str)) {
    // Split the word into the directory part as typed (kept verbatim in
    // every candidate) and the partial final component being completed.
    let (typed_dir, partial) = match word.rsplit_once('/') {
        Some((d, p)) => (&word[..d.len() + 1], p),
        None => ("", word),
    };
    let Some(dir_abs) = resolve(typed_dir) else { return };
    let mut push = |name: &str, dir: bool| {
        if !name.starts_with(partial) || name == "." || name == ".." {
            return;
        }
        let mut buf = [0u8; 160];
        let mut l = 0;
        for part in [typed_dir, name, if dir { "/" } else { "" }] {
            let b = part.as_bytes();
            if l + b.len() > buf.len() {
                return;
            }
            buf[l..l + b.len()].copy_from_slice(b);
            l += b.len();
        }
        if let Ok(s) = core::str::from_utf8(&buf[..l]) {
            emit(s);
        }
    };
    match dir_abs.as_str().trim_end_matches('/') {
        "" => {
            push("dev", true);
            push("dt", true);
            push("mnt", true);
            push("rom", true);
        }
        "/rom" => {
            for (name, _) in ROM_FILES {
                push(name, false);
            }
        }
        "/dev" => thyra_kernel::dev::for_each(|d| push(d.name, false)),
        "/mnt" => {
            for e in MOUNT_TABLE.lock().iter().flatten() {
                push(e.name(), true);
            }
        }
        p if p == "/dt" || p.starts_with("/dt/") => {
            let Some(fdt) = fdt() else { return };
            let node_path = &p["/dt".len()..];
            let node_path = if node_path.is_empty() { "/" } else { node_path };
            let Ok(Some(node)) = fdt.find(node_path) else { return };
            let mut children = node.children();
            while let Ok(Some(c)) = children.next() {
                push(c.name(), true);
            }
            if cmd == "cat" {
                // Properties are cattable, so they complete there too.
                let mut props = node.properties();
                while let Ok(Some(pr)) = props.next() {
                    push(pr.name, false);
                }
            }
        }
        p if p.starts_with("/mnt/") => {
            let _ = with_volume(p, |vol, inner| {
                let _ = vol.list(inner, |e| push(e.name(), e.is_dir));
            });
        }
        _ => {}
    }
}

/// Install the completer on whichever core this image runs, so the
/// M4's remote shell completes too.
#[task(name = "tabcomp", prio = 1, stack = 2048, on = cores(0, 1))]
fn tabcomp(_: usize) {
    thyra_kernel::shell::set_completer(path_complete);
    thyra_kernel::shell::set_command_fallback(exec_fallback);
}

thyra_kernel::command!("mount", "mount [dev]: mount a block device at /mnt/<dev>", |args| {
    use thyra_kernel::dev;
    let dev = match args.trim() {
        "" => dev::first(dev::Class::Block),
        name => dev::by_name(name),
    };
    let Some(dev) = dev else {
        return kprintln!("no such block device (see `ls /dev`)");
    };
    let Some(ops) = dev.block else {
        return kprintln!("{}: not a block device", dev.name);
    };
    let mut table = MOUNT_TABLE.lock();
    if table.iter().flatten().any(|e| e.name() == dev.name) {
        return kprintln!("{} is already mounted at /mnt/{}", dev.name, dev.name);
    }
    let Some(slot) = table.iter_mut().find(|s| s.is_none()) else {
        return kprintln!("mount table full");
    };
    match thyra_fs::Volume::mount(RegistryDisk(ops)) {
        Err(e) => kprintln!("mount {}: {e:?}", dev.name),
        Ok(vol) => {
            let mut name = [0u8; 12];
            let len = dev.name.len().min(12);
            name[..len].copy_from_slice(&dev.name.as_bytes()[..len]);
            kprintln!(
                "mounted {} '{}' at /mnt/{} ({} clusters)",
                match vol.kind() {
                    thyra_fs::FatKind::Fat16 => "FAT16",
                    thyra_fs::FatKind::Fat32 => "FAT32",
                },
                vol.label(),
                dev.name,
                fmt_size(vol.cluster_bytes() as u64)
            );
            *slot = Some(MountEntry { name, name_len: len, vol });
        }
    }
});

thyra_kernel::command!("umount", "umount <name>: unmount /mnt/<name>", |args| {
    let name = args.trim();
    let mut table = MOUNT_TABLE.lock();
    match table.iter_mut().find(|e| e.as_ref().is_some_and(|e| e.name() == name)) {
        Some(slot) => {
            *slot = None;
            kprintln!("unmounted /mnt/{name}");
        }
        None => kprintln!("no such mount"),
    }
});

thyra_kernel::command!("mkfs", "mkfs <dev> yes: format <dev> as an empty FAT16 volume (DESTROYS it)", |args| {
    // The target is always named: a board with an SD slot AND a NOR
    // flash must never guess which one dies. Write policy stays with
    // the device: a read-only registration (the XMC's sd0) refuses the
    // first block and mkfs reports it.
    let mut words = args.split_whitespace();
    let (Some(name), confirm) = (words.next(), words.next()) else {
        return kprintln!("usage: mkfs <dev> yes (see `ls /dev`)");
    };
    let Some(dev) = thyra_kernel::dev::by_name(name) else {
        return kprintln!("no such device '{name}' (see `ls /dev`)");
    };
    let Some(ops) = dev.block else {
        return kprintln!("{}: not a block device", dev.name);
    };
    if confirm != Some("yes") {
        return kprintln!("this overwrites {} entirely. `mkfs {} yes` if you mean it", dev.name, dev.name);
    }
    let blocks = (ops.blocks)();
    if blocks == 0 {
        return kprintln!("mkfs {}: device will not state its size", dev.name);
    }
    unmount_all(); // a stale mount would read the old world
    match thyra_fs::mkfs::mkfs(&mut RegistryDisk(ops), blocks) {
        Err(e) => kprintln!("mkfs {}: failed ({e:?})", dev.name),
        Ok(()) => kprintln!(
            "empty FAT16 volume on {} ({} blocks); `mount {}`, then `cp /rom/...` to populate",
            dev.name, blocks, dev.name
        ),
    }
});

/// Human sizes the way `df -h` writes them: one decimal below 10.
/// Renders through `f.pad` so `{:>6}`-style column widths hold.
fn fmt_size(bytes: u64) -> impl core::fmt::Display {
    struct H(u64);
    impl core::fmt::Display for H {
        fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
            let (val, unit) = match self.0 {
                b if b >= 1 << 30 => (b * 10 >> 30, "G"),
                b if b >= 1 << 20 => (b * 10 >> 20, "M"),
                b if b >= 1 << 10 => (b * 10 >> 10, "K"),
                b => (b * 10, "B"),
            };
            let mut buf = [0u8; 12];
            let mut c = crate::shell::SmallCell { buf: &mut buf, len: 0 };
            use core::fmt::Write;
            if val < 100 {
                let _ = write!(c, "{}.{}{}", val / 10, val % 10, unit);
            } else {
                let _ = write!(c, "{}{}", val / 10, unit);
            }
            let len = c.len;
            f.pad(core::str::from_utf8(&buf[..len]).unwrap_or("?"))
        }
    }
    H(bytes)
}

/// Borrowed write-into-buffer helper for padded custom Display impls.
struct SmallCell<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl core::fmt::Write for SmallCell<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

thyra_kernel::command!("df", "df: free space on every mounted volume", |_| {
    let mut table = MOUNT_TABLE.lock();
    let (mut n, mut tsize, mut tused) = (0u32, 0u64, 0u64);
    kprintln!("{:<10} {:>6} {:>6} {:>6} {:>4}  mounted on", "volume", "size", "used", "avail", "use%");
    for e in table.iter_mut().flatten() {
        let cb = e.vol.cluster_bytes() as u64;
        let total = e.vol.total_data_clusters() as u64 * cb;
        let free = match e.vol.free_clusters() {
            Ok(f) => f as u64 * cb,
            Err(err) => return kprintln!("df: {}: {err:?}", e.name()),
        };
        let used = total - free;
        let pct = if total > 0 { used * 100 / total } else { 0 };
        kprintln!(
            "{:<10} {:>6} {:>6} {:>6} {:>3}%  /mnt/{}",
            e.name(),
            fmt_size(total),
            fmt_size(used),
            fmt_size(free),
            pct,
            e.name(),
        );
        n += 1;
        tsize += total;
        tused += used;
    }
    if n == 0 {
        kprintln!("(nothing mounted; try `mount`)");
    } else if n > 1 {
        kprintln!(
            "{:<10} {:>6} {:>6} {:>6} {:>3}%",
            "total",
            fmt_size(tsize),
            fmt_size(tused),
            fmt_size(tsize - tused),
            if tsize > 0 { tused * 100 / tsize } else { 0 },
        );
    }
});

/// Volume name + inner path of an `/mnt/...` path.
fn mnt_split(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/mnt/")?;
    Some(match rest.split_once('/') {
        Some((n, i)) => (n, i),
        None => (rest, ""),
    })
}

/// Copy `src` (an `/mnt` file or a `/rom` built-in) to `dst` under
/// `/mnt`. A `dst` naming an existing directory receives the file
/// under its source name, like Unix cp.
fn do_cp(src: &str, dst: &str) -> Result<u32, &'static str> {
    // Resolve "into a directory" up front: append the source's base
    // name when dst is a directory (or a volume root).
    let mut joined = [0u8; PATH_MAX];
    let mut jlen = 0usize;
    let dst_is_dir = with_volume(dst, |vol, inner| {
        inner.is_empty() || matches!(vol.list(inner, |_| ()), Ok(()))
    })
    .unwrap_or(false);
    let dst = if dst_is_dir {
        let base = src.rsplit('/').next().unwrap_or("");
        for part in [dst, "/", base] {
            if jlen + part.len() > PATH_MAX {
                return Err("path too long");
            }
            joined[jlen..jlen + part.len()].copy_from_slice(part.as_bytes());
            jlen += part.len();
        }
        core::str::from_utf8(&joined[..jlen]).map_err(|_| "bad path")?
    } else {
        dst
    };
    let (dname, dinner) = mnt_split(dst).ok_or("destination must be under /mnt")?;

    if let Some(rom) = rom_file(src) {
        let mut table = MOUNT_TABLE.lock();
        let e = table
            .iter_mut()
            .flatten()
            .find(|e| e.name() == dname)
            .ok_or("no such mount (try `mount`)")?;
        let mut w = e.vol.create(dinner).map_err(copy_err)?;
        w.write(&mut e.vol, rom).map_err(copy_err)?;
        return w.finish(&mut e.vol).map_err(copy_err);
    }

    let (sname, sinner) = mnt_split(src).ok_or("source must be under /mnt or /rom")?;
    let mut table = MOUNT_TABLE.lock();
    if sname == dname {
        let e = table
            .iter_mut()
            .flatten()
            .find(|e| e.name() == sname)
            .ok_or("no such mount (try `mount`)")?;
        if sinner.eq_ignore_ascii_case(dinner) {
            return Err("source and destination are the same file");
        }
        return e.vol.copy(sinner, dinner).map_err(copy_err);
    }
    // Different volumes: name the missing one before borrowing both
    // (a typo'd volume should say so, not shrug about "both").
    if !table.iter().flatten().any(|e| e.name() == sname) {
        return Err("source volume is not mounted (see `mount`)");
    }
    if !table.iter().flatten().any(|e| e.name() == dname) {
        return Err("destination volume is not mounted (see `mount`)");
    }
    // Split the (two-slot) mount table so both sides are borrowed at
    // once, and stream reader into writer.
    let (a, b) = table.split_at_mut(1);
    let (se, de) = match (a[0].as_mut(), b[0].as_mut()) {
        (Some(x), Some(y)) if x.name() == sname && y.name() == dname => (x, y),
        (Some(x), Some(y)) if y.name() == sname && x.name() == dname => (y, x),
        _ => return Err("volumes must be mounted"),
    };
    let mut w = de.vol.create(dinner).map_err(copy_err)?;
    let mut werr = None;
    se.vol
        .read_with(sinner, |chunk| match w.write(&mut de.vol, chunk) {
            Ok(()) => true,
            Err(e) => {
                werr = Some(e);
                false
            }
        })
        .map_err(copy_err)?;
    if let Some(e) = werr {
        return Err(copy_err(e));
    }
    w.finish(&mut de.vol).map_err(copy_err)
}

fn copy_err(e: thyra_fs::FsError) -> &'static str {
    match e {
        thyra_fs::FsError::NotFound => "no such file",
        thyra_fs::FsError::IsADirectory => "is a directory",
        thyra_fs::FsError::NotADirectory => "not a directory",
        thyra_fs::FsError::Full => "no space left",
        thyra_fs::FsError::NotEmpty => "directory not empty",
        // The device said no, not the filesystem: the XMC's sd0
        // refuses all writes by policy (the slot holds the user's own
        // card; see the board README).
        thyra_fs::FsError::Io(thyra_hal::BusError::Nack) => "device is read-only",
        thyra_fs::FsError::Io(_) => "I/O error",
        _ => "filesystem error",
    }
}

thyra_kernel::command!("cp", "cp <src> <dst>: copy a file (/rom or /mnt to /mnt)", |args| {
    let mut w = args.split_whitespace();
    let (Some(s), Some(d), None) = (w.next(), w.next(), w.next()) else {
        return kprintln!("usage: cp <src> <dst>");
    };
    let (Some(src), Some(dst)) = (resolve(s), resolve(d)) else {
        return kprintln!("cp: path too long");
    };
    match do_cp(src.as_str(), dst.as_str()) {
        Err(e) => kprintln!("cp: {e}"),
        Ok(bytes) => kprintln!("{bytes} bytes copied"),
    }
});

thyra_kernel::command!("mv", "mv <src> <dst>: move or rename a file", |args| {
    let mut w = args.split_whitespace();
    let (Some(s), Some(d), None) = (w.next(), w.next(), w.next()) else {
        return kprintln!("usage: mv <src> <dst>");
    };
    let (Some(src), Some(dst)) = (resolve(s), resolve(d)) else {
        return kprintln!("mv: path too long");
    };
    let (src, dst) = (src.as_str(), dst.as_str());
    let (Some((sname, sinner)), Some((dname, _))) = (mnt_split(src), mnt_split(dst)) else {
        return kprintln!("mv: both paths must be under /mnt");
    };
    let _ = sinner;
    if sname == dname {
        // Same volume: a rename, no data movement.
        let din = mnt_split(dst).map(|(_, i)| i).unwrap_or("");
        return match with_volume(src, |vol, sin| vol.rename(sin, din)) {
            Err(msg) => kprintln!("mv: {msg}"),
            Ok(Err(e)) => kprintln!("mv: {}", copy_err(e)),
            Ok(Ok(())) => {}
        };
    }
    // Cross-volume: copy, then delete the source.
    match do_cp(src, dst) {
        Err(e) => kprintln!("mv: {e}"),
        Ok(_) => match with_volume(src, |vol, inner| vol.remove(inner)) {
            Err(msg) => kprintln!("mv: copied, but: {msg}"),
            Ok(Err(e)) => kprintln!("mv: copied, but: {}", copy_err(e)),
            Ok(Ok(())) => {}
        },
    }
});

thyra_kernel::command!("rm", "rm <file>: delete a file", |args| {
    let Some(p) = resolve(args.trim()) else {
        return kprintln!("rm: path too long");
    };
    match with_volume(p.as_str(), |vol, inner| vol.remove(inner)) {
        Err(msg) => kprintln!("rm: {msg}"),
        Ok(Err(thyra_fs::FsError::IsADirectory)) => kprintln!("rm: is a directory (try rmdir)"),
        Ok(Err(e)) => kprintln!("rm: {}", copy_err(e)),
        Ok(Ok(())) => {}
    }
});

thyra_kernel::command!("mkdir", "mkdir <dir>: create a directory", |args| {
    let Some(p) = resolve(args.trim()) else {
        return kprintln!("mkdir: path too long");
    };
    match with_volume(p.as_str(), |vol, inner| vol.mkdir(inner)) {
        Err(msg) => kprintln!("mkdir: {msg}"),
        Ok(Err(e)) => kprintln!("mkdir: {}", copy_err(e)),
        Ok(Ok(())) => {}
    }
});

thyra_kernel::command!("rmdir", "rmdir <dir>: remove an empty directory", |args| {
    let Some(p) = resolve(args.trim()) else {
        return kprintln!("rmdir: path too long");
    };
    match with_volume(p.as_str(), |vol, inner| vol.rmdir(inner)) {
        Err(msg) => kprintln!("rmdir: {msg}"),
        Ok(Err(e)) => kprintln!("rmdir: {}", copy_err(e)),
        Ok(Ok(())) => {}
    }
});

thyra_kernel::command!("ls", "ls [path]: list /dev, /dt, /mnt and files", |args| {
    let Some(resolved) = resolve(args.trim()) else {
        return kprintln!("ls: path too long");
    };
    let path = resolved.as_str();
    match path.trim_end_matches('/') {
        "" => {
            kprintln!("  dev/");
            kprintln!("  dt/");
            kprintln!("  mnt/");
            kprintln!("  rom/");
        }
        "/rom" => {
            for (name, data) in ROM_FILES {
                kprintln!("  {:>9}  {}", data.len(), name);
            }
        }
        "/dev" => {
            let mut n = 0;
            thyra_kernel::dev::for_each(|d| {
                kprintln!("  {:<10} {:<8} {}", d.name, d.class.as_str(), d.info);
                n += 1;
            });
            if n == 0 {
                kprintln!("  (no devices registered on this core)");
            }
        }
        "/mnt" => {
            let table = MOUNT_TABLE.lock();
            let mut n = 0;
            for e in table.iter().flatten() {
                kprintln!("  {}/", e.name());
                n += 1;
            }
            if n == 0 {
                kprintln!("  (nothing mounted; try `mount`)");
            }
        }
        p if p == "/dt" || p.starts_with("/dt/") => {
            let Some(fdt) = fdt() else {
                return kprintln!("no device tree on this kernel");
            };
            let node = p.strip_prefix("/dt").unwrap_or("/");
            if let Err(e) = dt_ls(&fdt, if node.is_empty() { "/" } else { node }) {
                kprintln!("ls: malformed tree ({e:?})");
            }
        }
        p if p.starts_with("/mnt/") => {
            match with_volume(p, |vol, inner| {
                vol.list(inner, |e| {
                    kprintln!("  {:>9}  {}{}", e.size, e.name(), if e.is_dir { "/" } else { "" });
                })
            }) {
                Err(msg) => kprintln!("ls: {msg}"),
                Ok(Err(e)) => kprintln!("ls: {e:?}"),
                Ok(Ok(())) => {}
            }
        }
        _ => kprintln!("ls: no such path (try /, /dev, /dt, /mnt, /rom)"),
    }
});

thyra_kernel::command!("cat", "cat <path>: a file, a device, a tree node", |args| {
    if args.trim().is_empty() {
        return kprintln!("usage: cat </dev/x | /dt/node | /mnt/vol/file>");
    }
    let Some(resolved) = resolve(args.trim()) else {
        return kprintln!("cat: path too long");
    };
    let path = resolved.as_str();
    if let Some(name) = path.strip_prefix("/dev/") {
        return match thyra_kernel::dev::by_name(name.trim_end_matches('/')) {
            Some(d) => kprintln!("{} ({}): {}", d.name, d.class.as_str(), d.info),
            None => kprintln!("cat: no such device"),
        };
    }
    if path.starts_with("/rom/") {
        return match rom_file(path) {
            Some(data) => {
                print_bytes(&data[..data.len().min(4096)]);
                kprintln!("");
            }
            None => kprintln!("cat: no such built-in (see `ls /rom`)"),
        };
    }
    if let Some(node) = path.strip_prefix("/dt") {
        let Some(fdt) = fdt() else {
            return kprintln!("no device tree on this kernel");
        };
        let node = if node.is_empty() { "/" } else { node };
        if let Err(e) = dt_cat(&fdt, node) {
            kprintln!("cat: malformed tree ({e:?})");
        }
        return;
    }
    const CAP: usize = 4096;
    let mut shown = 0usize;
    match with_volume(path, |vol, inner| {
        vol.read_with(inner, |chunk| {
            let take = chunk.len().min(CAP - shown);
            print_bytes(&chunk[..take]);
            shown += take;
            shown < CAP
        })
    }) {
        Err(msg) => kprintln!("cat: {msg}"),
        Ok(Err(e)) => kprintln!("cat: {e:?}"),
        Ok(Ok(size)) => {
            if (size as usize) > shown {
                kprintln!("... ({size} bytes total, first {shown} shown)");
            }
        }
    }
});

thyra_kernel::command!("fsum", "fsum <file>: FNV-1a checksum (under /mnt)", |args| {
    if args.trim().is_empty() {
        return kprintln!("usage: fsum /mnt/<vol>/<file>");
    }
    let Some(resolved) = resolve(args.trim()) else {
        return kprintln!("fsum: path too long");
    };
    let path = resolved.as_str();
    let mut hash: u32 = 0x811C_9DC5;
    let mut bytes = 0usize;
    if path.starts_with("/rom/") {
        return match rom_file(path) {
            Some(data) => {
                for &b in data {
                    hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
                }
                kprintln!("fnv1a {hash:#010x}, {} bytes", data.len());
            }
            None => kprintln!("fsum: no such built-in (see `ls /rom`)"),
        };
    }
    match with_volume(path, |vol, inner| {
        vol.read_with(inner, |chunk| {
            for &b in chunk {
                hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
            }
            bytes += chunk.len();
            true
        })
    }) {
        Err(msg) => kprintln!("fsum: {msg}"),
        Ok(Err(e)) => kprintln!("fsum: {e:?}"),
        Ok(Ok(size)) => kprintln!("fnv1a {hash:#010x}, {bytes} bytes (dir says {size})"),
    }
});

/// Print file bytes: text passes through, anything else shows as '.'
/// (the console is not the place for raw binary).
fn print_bytes(chunk: &[u8]) {
    for &b in chunk {
        match b {
            b'\n' => kprintln!(""),
            b'\r' => {}
            0x20..=0x7E | b'\t' => kprint!("{}", b as char),
            _ => kprint!("."),
        }
    }
}

// ---- RTD1619B (XpressReal T3) driver test bench ----------------------------

#[cfg(feature = "rtd16xx-bench")]
mod rtd16xx_hw {
    use super::*;
    use board_current as board;
    use thyra_drivers::rtd16xx::thermal::Thermal;

    thyra_kernel::command!("temp", "die temperature (RTD1619B sensor)", |_| {
        // SAFETY: the board declares both blocks and the shell is the
        // only user.
        let t = unsafe { Thermal::new(board::THERMAL.base, board::SCPU_WRAPPER.base) };
        t.configure();
        thyra_kernel::sched::sleep_ms(thyra_drivers::rtd16xx::thermal::SETTLE_MS);
        let (s0, s1) = t.status();
        let mc = t.read_millicelsius();
        kprintln!(
            "die temperature {}.{:02} degC (status {s0:#010x} {s1:#010x})",
            mc / 1000,
            (mc % 1000).unsigned_abs() / 10
        );
    });
}

// ---- XMC4 driver test bench ------------------------------------------------

#[cfg(feature = "xmc4-bench")]
mod xmc_hw {
    use super::*;
    use thyra_drivers::xmc4::{ccu4, dts, fce};

    thyra_kernel::command!("temp", "die temperature (SCU DTS)", |_| {
        match dts::measure() {
            None => kprintln!("dts: measurement timeout"),
            Some((raw, milli_c)) => kprintln!(
                "die temperature {}.{:02} degC (raw {raw})",
                milli_c / 1000,
                (milli_c % 1000).unsigned_abs() / 10
            ),
        }
    });

    thyra_kernel::command!("now", "microsecond timebase (CCU4)", |_| {
        kprintln!("micros: {}", ccu4::micros()); // started by the platform
    });

    thyra_kernel::command!("crc", "hardware CRC vs soft cross-check (FCE)", |_| {
        let mut c = fce::Crc::new();
        let data = [0x12345678u32, 0x9ABCDEF0, 0xDEADBEEF, 0xC0FFEE00];
        let hw = c.checksum(&data);
        // Verified on silicon: the FCE computes the same CRC-32/MPEG-2 as
        // the STM32 CRC unit (both give 0x24964540 for this data), so one
        // reference implementation serves both boards.
        let mut sw: u32 = 0xFFFF_FFFF;
        for &w in &data {
            sw ^= w;
            for _ in 0..32 {
                sw = if sw & 0x8000_0000 != 0 { (sw << 1) ^ 0x04C1_1DB7 } else { sw << 1 };
            }
        }
        kprintln!(
            "crc32 hw {hw:#010x}, soft {sw:#010x}: {}",
            if hw == sw { "MATCH" } else { "MISMATCH" }
        );
    });

    // ---- microSD slot ------------------------------------------------------

    use board_current as board;
    use thyra_drivers::xmc4::{gpio, sdmmc};
    use thyra_kernel::sync::Mutex;

    /// The registry's handle: lazily brought up, dropped on error so the
    /// next operation re-runs the full identification.
    static SD_DEV: Mutex<Option<sdmmc::SdCard>> = Mutex::new(None);

    fn sd_up() -> Result<sdmmc::SdCard, sdmmc::Error> {
        for p in board::SD_PINS {
            gpio::Pin::from_ref(p).hardware_control();
        }
        sdmmc::SdCard::init()
    }

    fn sd_op<R>(
        f: impl FnOnce(&mut sdmmc::SdCard) -> Result<R, sdmmc::Error>,
    ) -> Result<R, thyra_hal::BusError> {
        let mut guard = SD_DEV.lock();
        if guard.is_none() {
            *guard = Some(sd_up().map_err(|_| thyra_hal::BusError::Timeout)?);
        }
        let r = f(guard.as_mut().unwrap()).map_err(|_| thyra_hal::BusError::Timeout);
        if r.is_err() {
            *guard = None;
        }
        r
    }

    fn sd_read(lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
        sd_op(|c| c.read_block(lba, buf))
    }

    /// Write policy comes from the board tree (`thyra,read-only` on
    /// the sdmmc node): this board declares the slot read-only, since
    /// the card in it is the user's own. The refusal is Nack, which
    /// the shell reports as "device is read-only".
    fn sd_write(lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
        if board::SDMMC_READ_ONLY {
            return Err(thyra_hal::BusError::Nack);
        }
        sd_op(|c| c.write_block(lba, buf))
    }

    fn sd_blocks() -> u32 {
        sd_op(|c| Ok(c.capacity_blocks())).unwrap_or(0)
    }

    static SD_OPS: thyra_kernel::dev::BlockOps =
        thyra_kernel::dev::BlockOps { read: sd_read, write: sd_write, blocks: sd_blocks };
    static SD_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
        name: "sd0",
        class: thyra_kernel::dev::Class::Block,
        info: if board::SDMMC_READ_ONLY {
            "microSD slot on SDMMC (1-bit, 24 MHz, read-only by board policy)"
        } else {
            "microSD slot on SDMMC (1-bit, 24 MHz)"
        },
        block: Some(&SD_OPS),
    };
    static CONSOLE_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
        name: "console",
        class: thyra_kernel::dev::Class::Console,
        info: "USIC0_CH0 via J-Link VCP, 115200 8N1",
        block: None,
    };

    thyra_kernel::command!("sdinfo", "identify the card in the microSD slot", |_| {
        match sd_op(|c| {
            let (name, cap, ccs) = (c.name(), c.capacity_blocks(), c.block_addressed());
            Ok((name, cap, ccs))
        }) {
            Err(_) => kprintln!("sd: no card answered (slot empty?)"),
            Ok((name, cap, ccs)) => kprintln!(
                "sd: '{}' {} MiB ({}, 24 MHz, 1-bit)",
                core::str::from_utf8(&name).unwrap_or("?????").trim(),
                cap / 2048,
                if ccs { "SDHC/SDXC" } else { "SDSC" },
            ),
        }
    });

    thyra_kernel::command!("sddiag", "sddiag [blocks]: bulk-read soak with progress", |args| {
        let count: u32 = args.trim().parse().unwrap_or(1024);
        let mut buf = [0u8; 512];
        let mut sum: u32 = 0x811c_9dc5;
        for lba in 0..count {
            if let Err(e) = sd_read(lba, &mut buf) {
                let (ps, norm, err, clk) = sdmmc::regs();
                kprintln!("sddiag: block {lba} failed ({e:?})");
                return kprintln!(
                    "  present {ps:#010x} int {norm:#06x} err {err:#06x} clk {clk:#06x}"
                );
            }
            for &b in &buf {
                sum = (sum ^ b as u32).wrapping_mul(0x0100_0193);
            }
            if lba % 256 == 255 {
                kprintln!("  {} blocks ok", lba + 1);
            }
        }
        kprintln!("sddiag: {count} blocks, fnv1a {sum:#010x}");
    });

    // ---- on-board QSPI NOR flash -------------------------------------------
    // The 32-Mbit N25Q032A behind USIC2_CH1 (board manual Table 8); the
    // one storage device on this board that is OURS to write, unlike
    // the microSD policy above. Plain-SPI mode 3 at ~12 MHz, chip
    // select and the WP#/HOLD# straps as GPIOs.

    use thyra_drivers::spinor::{self, SpiNor};
    use thyra_drivers::xmc4::usic_spi::UsicSpi;
    use thyra_hal::OutputPin;

    type Nor = SpiNor<UsicSpi, gpio::Output>;

    static QFLASH: Mutex<Option<Nor>> = Mutex::new(None);
    /// RMW scratch for [`spinor`]'s rewrite path. Its own static, NOT
    /// a field of the flash handle: a 4 KiB value materializing on the
    /// shell task's 8 KiB stack on the way into the mutex was a hard
    /// fault, found the hard way (the MPU guard slots were exhausted,
    /// so the overflow faulted raw instead of being caught).
    static QSCRATCH: Mutex<[u8; spinor::SUBSECTOR]> = Mutex::new([0; spinor::SUBSECTOR]);

    /// The two halves as one [`thyra_hal::BlockDevice`] (what mkfs
    /// wants to see).
    struct Qflash<'a> {
        nor: &'a mut Nor,
        scratch: &'a mut [u8; spinor::SUBSECTOR],
    }

    impl thyra_hal::BlockDevice for Qflash<'_> {
        fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
            self.nor.read_block(lba, buf)
        }
        fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
            self.nor.write_block(lba, buf, self.scratch)
        }
    }

    fn qflash_up() -> Option<(Nor, [u8; 3])> {
        for p in [board::QSPI_NCS, board::QSPI_WP, board::QSPI_HOLD] {
            gpio::Pin::from_ref(p).into_output().set_high();
        }
        for p in [board::QSPI_CLK, board::QSPI_MOSI] {
            let pin = gpio::Pin::from_ref(p);
            pin.output_strength(1); // strong, medium edge
            pin.set_mode(gpio::Mode::Alt(p.af));
        }
        gpio::Pin::from_ref(board::QSPI_MISO).set_mode(gpio::Mode::InputTristate);
        thyra_drivers::xmc4::scu::enable_set1(thyra_drivers::xmc4::scu::PERIPH1_USIC2);
        // SAFETY: clock and reset handled the line above; the board
        // tree owns the base address.
        let bus = unsafe { UsicSpi::new(board::QSPI.base) };
        let hz = match thyra_kernel::measure_cpu_hz() {
            0 => 144_000_000,
            h => h,
        };
        bus.init(hz, 12_000_000, board::QSPI_DX0_SOURCE);
        let cs = gpio::Pin::from_ref(board::QSPI_NCS).into_output();
        SpiNor::probe(bus, cs)
    }

    fn qflash_op<R>(
        f: impl FnOnce(&mut Qflash) -> Result<R, thyra_hal::BusError>,
    ) -> Result<R, thyra_hal::BusError> {
        let mut guard = QFLASH.lock();
        if guard.is_none() {
            *guard = Some(qflash_up().ok_or(thyra_hal::BusError::Timeout)?.0);
        }
        let mut scratch = QSCRATCH.lock();
        let r = f(&mut Qflash { nor: guard.as_mut().unwrap(), scratch: &mut scratch });
        if r.is_err() {
            *guard = None;
        }
        r
    }

    fn qflash_read(lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
        qflash_op(|q| q.nor.read_block(lba, buf))
    }

    fn qflash_write(lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
        qflash_op(|q| {
            let Qflash { nor, scratch } = q;
            nor.write_block(lba, buf, scratch)
        })
    }

    fn qflash_blocks() -> u32 {
        qflash_op(|q| Ok(q.nor.blocks())).unwrap_or(0)
    }

    static QFLASH_OPS: thyra_kernel::dev::BlockOps = thyra_kernel::dev::BlockOps {
        read: qflash_read,
        write: qflash_write,
        blocks: qflash_blocks,
    };
    static QFLASH_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
        name: "flash0",
        class: thyra_kernel::dev::Class::Block,
        info: "4 MiB N25Q032A NOR on USIC2_CH1 (SPI mode 3, 12 MHz)",
        block: Some(&QFLASH_OPS),
    };

    thyra_kernel::command!("flashid", "JEDEC id of the QSPI NOR flash", |_| {
        let mut guard = QFLASH.lock();
        if guard.is_none() {
            match qflash_up() {
                None => return kprintln!("qspi: no response (bus floats)"),
                Some((q, id)) => {
                    kprintln!(
                        "jedec {:02x} {:02x} {:02x}: {} KiB{}",
                        id[0], id[1], id[2],
                        (1usize << id[2]) / 1024,
                        if id == [0x20, 0xBA, 0x16] { " (Micron N25Q032A): PASS" } else { "" },
                    );
                    *guard = Some(q);
                }
            }
        } else {
            kprintln!("qspi: up (probed earlier); lsdev shows flash0");
        }
    });

    /// One-shot: put this board's devices in the registry, then exit.
    #[task(name = "devreg", prio = 1, stack = 2048, on = Placement::core(0))]
    fn devreg(_: usize) {
        for d in [&SD_DEVICE, &QFLASH_DEVICE, &CONSOLE_DEVICE] {
            if !thyra_kernel::dev::register(d) {
                kprintln!("devreg: could not register {}", d.name);
            }
        }
        #[cfg(feature = "board-devices")]
        thyra_kernel::api::set_led_hook(crate::board_cmds::led_hook);
    }
}

// ---- STM32H7 driver test bench ---------------------------------------------

#[cfg(feature = "nrf53-bench")]
mod nrf_hw {
    use core::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use board_current as board;
    use thyra_drivers::nrf53::pwm;

    static CYCLING: AtomicBool = AtomicBool::new(true);

    /// Hue wheel position (0..768) to RGB in per mille: three linear
    /// crossfades, red to green to blue and back.
    fn wheel(pos: u32) -> (u16, u16, u16) {
        let seg = (pos / 256) % 3;
        let up = ((pos % 256) * pwm::TOP as u32 / 255) as u16;
        let down = pwm::TOP - up;
        match seg {
            0 => (down, up, 0),
            1 => (0, down, up),
            _ => (up, 0, down),
        }
    }

    /// The whole hue wheel every five seconds on the RGB LED. While
    /// this owns the pads (PWM PSEL), the `led` command has no visible
    /// effect; `colorcycle off` parks the LED dark.
    #[task(name = "colorcycle", prio = 3, stack = 2048, on = core(0))]
    fn colorcycle_main(_: usize) {
        let mut led = pwm::Rgb::new(
            board::LED_NODES[0].pin,
            board::LED_NODES[1].pin,
            board::LED_NODES[2].pin,
        );
        const PERIOD_MS: u32 = 5000;
        const STEP_MS: u32 = 20;
        let mut t = 0u32;
        loop {
            if CYCLING.load(Ordering::Relaxed) {
                let (r, g, b) = wheel(t * 768 / PERIOD_MS);
                led.set(r, g, b);
                t = (t + STEP_MS) % PERIOD_MS;
            } else {
                led.set(0, 0, 0);
                t = 0;
            }
            sched::sleep_ms(STEP_MS);
        }
    }

    thyra_kernel::command!("colorcycle", "colorcycle on|off: 5 s hue wheel on the RGB LED", |args| {
        match args.trim() {
            "on" | "" => {
                CYCLING.store(true, Ordering::Relaxed);
                kprintln!("colorcycle: on (full wheel every 5 s)");
            }
            "off" => {
                CYCLING.store(false, Ordering::Relaxed);
                kprintln!("colorcycle: off");
            }
            _ => kprintln!("usage: colorcycle [on|off]"),
        }
    });
}

#[cfg(feature = "stm32h7-bench")]
mod hw {
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;
    use board_current as board;
    use thyra_drivers::stm32h7::{
        adc, crc, dac, dma, dma2d, eth, fmc, gpio, hsem, i2c, iwdg, ltdc, quadspi, rcc, rtc,
        sdmmc, tim,
    };
    use thyra_hal::I2cBus;
    use thyra_kernel::sync::Mutex;

    thyra_kernel::command!("temp", "die temperature + vdda (ADC)", |_| {
        match adc::Adc::new() {
            None => kprintln!("adc: bring-up failed"),
            Some(mut a) => match (a.temperature_mc(), a.vdda_mv()) {
                (Some(t), Some(v)) => kprintln!(
                    "die temperature {}.{:03} degC, vdda {v} mV",
                    t / 1000,
                    (t % 1000).unsigned_abs()
                ),
                _ => kprintln!("adc: conversion timeout"),
            },
        }
    });

    thyra_kernel::command!("now", "microsecond timebase (TIM2)", |_| {
        static INIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !INIT.swap(true, core::sync::atomic::Ordering::AcqRel) {
            tim::micros_init();
        }
        kprintln!("micros: {}", tim::micros());
    });

    /// Route I2C4's pins and clock once; every user shares the bus.
    fn i2c4_up() -> i2c::I2c {
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            let scl = gpio::Pin::from_ref(board::I2C4_SCL);
            scl.open_drain();
            scl.into_alternate(board::I2C4_SCL.af);
            let sda = gpio::Pin::from_ref(board::I2C4_SDA);
            sda.open_drain();
            sda.into_alternate(board::I2C4_SDA.af);
            thyra_drivers::stm32h7::rcc::enable(thyra_drivers::stm32h7::rcc::APB4ENR, 7);
        }
        i2c::I2c::new(&board::I2C4, i2c::timing_100khz_at_100mhz())
    }

    thyra_kernel::command!("i2cscan", "scan the on-board I2C4 bus", |_| {
        let mut bus = i2c4_up();
        let mut found = 0;
        for addr in 0x08..0x78u8 {
            if bus.write(addr, &[]).is_ok() {
                kprintln!(
                    "  {addr:#04x}{}",
                    match addr {
                        0x1a => " (WM8994 audio codec)",
                        0x38 => " (FT5336 touch)",
                        _ => "",
                    }
                );
                found += 1;
            }
        }
        kprintln!("{found} device(s) on I2C4");
        let mut id = [0u8; 2];
        match bus.write_read(0x1a, &[0x00, 0x00], &mut id) {
            Ok(()) => kprintln!("codec id register: {:#06x}", u16::from_be_bytes(id)),
            Err(e) => kprintln!("codec id read failed: {e:?}"),
        }
    });

    thyra_kernel::command!("crc", "hardware CRC vs soft cross-check", |_| {
        let mut c = crc::Crc::new();
        let data = [0x12345678u32, 0x9ABCDEF0, 0xDEADBEEF, 0xC0FFEE00];
        let hw = c.checksum(&data);
        let mut sw: u32 = 0xFFFF_FFFF;
        for &w in &data {
            sw ^= w;
            for _ in 0..32 {
                sw = if sw & 0x8000_0000 != 0 { (sw << 1) ^ 0x04C1_1DB7 } else { sw << 1 };
            }
        }
        kprintln!(
            "crc32 hw {hw:#010x}, soft {sw:#010x}: {}",
            if hw == sw { "MATCH" } else { "MISMATCH" }
        );
    });

    thyra_kernel::command!("dmatest", "64 KiB DMA mem-to-mem, verified", |_| {
        const SRC: usize = 0x2400_0000;
        const DST: usize = 0x2401_0000;
        const WORDS: usize = 16 * 1024;
        unsafe {
            for i in 0..WORDS {
                core::ptr::write_volatile((SRC as *mut u32).add(i), i as u32 ^ 0xA5A5_5A5A);
                core::ptr::write_volatile((DST as *mut u32).add(i), 0);
            }
            let t0 = timer::ticks();
            let ok = dma::Dma::new().copy_words(SRC as *const u32, DST as *mut u32, WORDS);
            let dt = timer::ticks().wrapping_sub(t0);
            if !ok {
                return kprintln!("dma: transfer timeout");
            }
            let mut errors = 0;
            for i in 0..WORDS {
                if core::ptr::read_volatile((DST as *const u32).add(i)) != i as u32 ^ 0xA5A5_5A5A {
                    errors += 1;
                }
            }
            kprintln!(
                "dma: 64 KiB mem-to-mem in {dt} tick(s), {errors} error(s): {}",
                if errors == 0 { "PASS" } else { "FAIL" }
            );
        }
    });

    thyra_kernel::command!("pwm", "pwm <0..100>: TIM1_CH1 on PA8 (Arduino D5), self-measured", |args| {
        let Ok(duty) = args.trim().parse::<u32>() else {
            return kprintln!("usage: pwm <duty 0..100>");
        };
        let duty = duty.min(100);
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            gpio::Pin::from_ref(board::ARDUINO_D5_TIM1_CH1)
                .into_alternate(board::ARDUINO_D5_TIM1_CH1.af);
        }
        let mut pwm = tim::Pwm::tim1(1, 1_000);
        pwm.set_duty_permille(duty * 10);
        // The proof needs no scope: IDR reflects the pad in AF mode, so
        // sampling it across many periods measures the actual duty.
        let probe = gpio::Pin::from_ref(board::ARDUINO_D5_TIM1_CH1);
        const N: u32 = 200_000;
        let mut high = 0u32;
        for _ in 0..N {
            if probe.level() {
                high += 1;
            }
        }
        let measured = (high * 100 + N / 2) / N;
        kprintln!(
            "pwm: set {duty} %, pad measures {measured} % ({N} samples): {}",
            if measured.abs_diff(duty) <= 3 { "PASS" } else { "FAIL" }
        );
    });

    thyra_kernel::command!("dac", "dac [code]: DAC1_OUT1 (PA4) read back via ADC1", |args| {
        let code: u16 = match args.trim() {
            "" => 2048,
            s => match s.parse() {
                Ok(c) if c < 4096 => c,
                _ => return kprintln!("usage: dac [0..4095]"),
            },
        };
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            gpio::Pin::from_ref(board::DAC1_OUT1).into_analog();
        }
        let mut d = dac::Dac::new();
        d.enable(1);
        d.set(1, code);
        sched::sleep_ms(1);
        let Some(mut a) = adc::Adc::adc1() else {
            return kprintln!("adc1: bring-up failed");
        };
        match a.read(board::DAC1_OUT1_ADC1_CH) {
            None => kprintln!("adc1: conversion timeout"),
            Some(raw) => {
                let read12 = (raw >> 4) as i32;
                let mv = read12 * 3300 / 4095;
                // The output buffer can't reach the rails; mid-codes
                // should land within ~3 % of full scale.
                let pass = (read12 - code as i32).unsigned_abs() <= 123;
                kprintln!(
                    "dac: wrote {code}, pad reads {read12} (~{mv} mV): {}",
                    if pass { "PASS" } else { "FAIL" }
                );
            }
        }
    });

    thyra_kernel::command!("date", "date [hh:mm:ss | yyyy-mm-dd]: RTC calendar", |args| {
        let Some((src, kept)) = rtc::init() else {
            return kprintln!("rtc: no oscillator came up");
        };
        let args = args.trim();
        if !args.is_empty() {
            let mut t = args.split(':');
            let mut d = args.split('-');
            let set_ok = if let (Some(h), Some(m), Some(s)) = (t.next(), t.next(), t.next()) {
                match (h.parse(), m.parse(), s.parse()) {
                    (Ok(h @ 0..24), Ok(m @ 0..60), Ok(s @ 0..60)) => rtc::set_hms(h, m, s),
                    _ => return kprintln!("usage: date [hh:mm:ss | yyyy-mm-dd]"),
                }
            } else if let (Some(y), Some(mo), Some(dy)) = (d.next(), d.next(), d.next()) {
                match (y.parse(), mo.parse(), dy.parse()) {
                    (Ok(y @ 2000..2100), Ok(mo @ 1..=12), Ok(dy @ 1..=31)) => rtc::set_ymd(y, mo, dy),
                    _ => return kprintln!("usage: date [hh:mm:ss | yyyy-mm-dd]"),
                }
            } else {
                return kprintln!("usage: date [hh:mm:ss | yyyy-mm-dd]");
            };
            if !set_ok {
                return kprintln!("rtc: set failed (INIT timeout)");
            }
        }
        let (h, m, s, y, mo, d) = rtc::now();
        kprintln!(
            "{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02} ({}{})",
            match src {
                rtc::Source::Lse => "LSE crystal",
                rtc::Source::Lsi => "LSI, ~1% off",
            },
            if kept { ", kept across reset" } else { ", freshly started" }
        );
    });

    /// Milliseconds between feeds; 0 = not armed (or deliberately
    /// starved via `wdg bite`).
    static WDG_PERIOD_MS: AtomicU32 = AtomicU32::new(0);

    #[task(name = "wdg-feed", prio = 1, stack = 2048, on = Placement::core(0))]
    fn wdg_feeder(_: usize) {
        loop {
            sched::sleep_ms(250);
            if WDG_PERIOD_MS.load(Ordering::Relaxed) != 0 {
                iwdg::feed();
            }
        }
    }

    thyra_kernel::command!("wdg", "wdg <1..32>|bite: IWDG1 (unstoppable by design)", |args| {
        if task::current_core().0 != 0 {
            return kprintln!("IWDG1 is the console core's watchdog; run this there");
        }
        match args.trim() {
            "bite" => {
                if WDG_PERIOD_MS.swap(0, Ordering::AcqRel) == 0 {
                    return kprintln!("watchdog not armed (wdg <seconds> first)");
                }
                kprintln!("feeder stopped: reset within the timeout, check `resetcause` after");
            }
            s => match s.parse::<u32>() {
                Ok(sec @ 1..=32) => {
                    iwdg::start(sec * 1000);
                    WDG_PERIOD_MS.store(sec * 1000, Ordering::Release);
                    kprintln!(
                        "IWDG1 armed: {sec} s timeout, feeder task keeps it fed; \
                         `wdg bite` lets it bite (there is no disarming)"
                    );
                }
                _ => kprintln!("usage: wdg <seconds 1..32> | wdg bite"),
            },
        }
    });

    thyra_kernel::command!("resetcause", "why the SoC last reset; `resetcause clear`", |args| {
        const FLAGS: [(u32, &str); 14] = [
            (22, "pin reset"),
            (23, "power-on"),
            (21, "brown-out"),
            (24, "software (M7)"),
            (25, "software (M4)"),
            (26, "IWDG1"),
            (27, "IWDG2"),
            (28, "WWDG1"),
            (29, "WWDG2"),
            (30, "low-power fault"),
            (17, "M7 core"),
            (18, "M4 core"),
            (19, "D1 domain exit"),
            (20, "D2 domain exit"),
        ];
        // SAFETY: read-only status register; the clear writes one
        // documented bit (RMVF).
        let rsr = unsafe { core::ptr::read_volatile(rcc::RSR as *const u32) };
        if args.trim() == "clear" {
            unsafe { core::ptr::write_volatile(rcc::RSR as *mut u32, rsr | (1 << 16)) };
            return kprintln!("reset flags cleared");
        }
        let mut any = false;
        for (bit, name) in FLAGS {
            if rsr & (1 << bit) != 0 {
                kprintln!("  {name}");
                any = true;
            }
        }
        if !any {
            kprintln!("no reset flags set (cleared since boot)");
        }
    });

    thyra_kernel::command!("hsem", "hsem [take|release <0..31>]: hardware semaphores", |args| {
        let mut w = args.split_whitespace();
        match (w.next(), w.next().and_then(|s| s.parse::<usize>().ok())) {
            (None, _) => {
                let mut held = 0;
                for i in 0..hsem::COUNT {
                    if let Some(h) = hsem::holder(i) {
                        kprintln!("  sem {i}: held by {}", hsem::master_name(h));
                        held += 1;
                    }
                }
                if held == 0 {
                    kprintln!("all {} semaphores free (this core: {})", hsem::COUNT, hsem::self_name());
                }
            }
            (Some("take"), Some(n)) if n < hsem::COUNT => match hsem::try_take(n) {
                true => kprintln!("sem {n}: taken by {}", hsem::self_name()),
                false => kprintln!(
                    "sem {n}: busy (held by {})",
                    hsem::holder(n).map(hsem::master_name).unwrap_or("nobody?")
                ),
            },
            (Some("release"), Some(n)) if n < hsem::COUNT => {
                hsem::release(n);
                match hsem::holder(n) {
                    None => kprintln!("sem {n}: free"),
                    Some(h) => kprintln!("sem {n}: still held by {} (not ours to release)", hsem::master_name(h)),
                }
            }
            _ => kprintln!("usage: hsem [take|release <0..31>]"),
        }
    });

    fn emmc_up() -> Result<(sdmmc::Emmc, [u32; 4]), sdmmc::Error> {
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            for p in [board::EMMC_CK, board::EMMC_CMD, board::EMMC_D0] {
                let pin = gpio::Pin::from_ref(p);
                pin.very_high_speed(); // 25 MHz CK needs real slew
                pin.pull_up(); // DAT/CMD idle released; no external pulls
                pin.into_alternate(p.af);
            }
        }
        sdmmc::Emmc::init()
    }

    thyra_kernel::command!("sdinfo", "identify the on-board eMMC (SDMMC1)", |_| {
        let (mut mmc, cid) = match emmc_up() {
            Err(e) => return kprintln!("emmc: init failed ({e:?})"),
            Ok(x) => x,
        };
        let (mid, name, psn) = sdmmc::decode_cid(&cid);
        let name = core::str::from_utf8(&name).unwrap_or("?");
        kprintln!(
            "eMMC \"{name}\" (manufacturer {mid:#04x}), serial {psn:#010x}, {}",
            if mmc.sector_mode() { "sector-addressed" } else { "byte-addressed" }
        );
        let mut ext = [0u8; 512];
        match mmc.read_ext_csd(&mut ext) {
            Err(e) => kprintln!("ext_csd: read failed ({e:?})"),
            Ok(()) => {
                let sectors = u32::from_le_bytes([ext[212], ext[213], ext[214], ext[215]]);
                kprintln!(
                    "capacity {} MiB ({sectors} sectors), ext_csd rev {}, device type {:#04x}",
                    sectors / 2048,
                    ext[192],
                    ext[196]
                );
            }
        }
    });

    thyra_kernel::command!("sddiag", "sddiag [hz]: staged eMMC read diagnostics", |args| {
        let (mut mmc, _) = match emmc_up() {
            Err(e) => return kprintln!("emmc: init failed ({e:?})"),
            Ok(x) => x,
        };
        if let Ok(hz) = args.trim().parse::<u32>() {
            mmc.set_data_hz(hz);
            kprintln!("data clock set to {hz} Hz");
        }
        match mmc.card_status() {
            Err(e) => kprintln!("CMD13 failed ({e:?})"),
            Ok(s) => kprintln!(
                "card status {s:#010x}: state {}, ready_for_data {}",
                (s >> 9) & 0xF,
                (s >> 8) & 1
            ),
        }
        let (resp, snaps, dcount, words) = mmc.diag_read(0);
        kprintln!("CMD17 resp1 {resp:#010x}");
        for (i, s) in snaps.iter().enumerate() {
            kprintln!("  sta[{i}] {s:#010x}");
        }
        kprintln!("dcount {dcount}, fifo words drained {words}");
        match mmc.card_status() {
            Err(e) => kprintln!("post status: CMD13 failed ({e:?})"),
            Ok(s) => kprintln!("post status {s:#010x} (state {})", (s >> 9) & 0xF),
        }
        match mmc.stop_transmission() {
            Err(e) => kprintln!("CMD12: {e:?}"),
            Ok(s) => kprintln!("CMD12 ok, status {s:#010x}"),
        }
        mmc.host_data_reset();
        // Write direction: host drives DAT0. LBA far outside the demo
        // volume's 64 MiB partition, so nothing of value is at risk.
        let junk = [0xA5u8; 512];
        match mmc.write_block(1_000_000, &junk) {
            Err(e) => kprintln!("write test: {e:?}"),
            Ok(()) => kprintln!("write test: OK (DAT0 host->card works)"),
        }
        let mut back = [0u8; 512];
        match mmc.read_block(1_000_000, &mut back) {
            Err(e) => kprintln!("readback: {e:?}"),
            Ok(()) => kprintln!(
                "readback: OK, {}",
                if back == junk { "data matches" } else { "DATA MISMATCH" }
            ),
        }
    });

    thyra_kernel::command!("sdread", "sdread [lba]: dump a block's first 64 bytes", |args| {
        let lba: u32 = match args.trim() {
            "" => 0,
            s => match s.parse() {
                Ok(n) => n,
                _ => return kprintln!("usage: sdread [lba]"),
            },
        };
        let (mut mmc, _) = match emmc_up() {
            Err(e) => return kprintln!("emmc: init failed ({e:?})"),
            Ok(x) => x,
        };
        let mut block = [0u8; 512];
        if let Err(e) = mmc.read_block(lba, &mut block) {
            return kprintln!("emmc: read failed ({e:?})");
        }
        for row in block[..64].chunks(16) {
            let line = heapless_hex(row);
            kprintln!("  {}", line.as_str());
        }
        // An MBR/GPT-formatted device ends block 0 with the boot
        // signature; report it as a plausibility check, not a must.
        if lba == 0 {
            kprintln!(
                "boot signature: {:02x}{:02x} {}",
                block[510],
                block[511],
                if block[510] == 0x55 && block[511] == 0xAA { "(MBR present)" } else { "(no MBR, fine)" }
            );
        }
    });

    /// Hex-format 16 bytes without allocating (no heap in the kernel).
    fn heapless_hex(bytes: &[u8]) -> heapless_str::HexLine {
        heapless_str::HexLine::from(bytes)
    }

    mod heapless_str {
        pub struct HexLine {
            buf: [u8; 48],
            len: usize,
        }

        impl HexLine {
            pub fn as_str(&self) -> &str {
                core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
            }
        }

        impl From<&[u8]> for HexLine {
            fn from(bytes: &[u8]) -> HexLine {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let mut l = HexLine { buf: [b' '; 48], len: 0 };
                for (i, b) in bytes.iter().take(16).enumerate() {
                    l.buf[i * 3] = HEX[(b >> 4) as usize];
                    l.buf[i * 3 + 1] = HEX[(b & 0xF) as usize];
                    l.len = i * 3 + 2;
                }
                l
            }
        }
    }

    // ---- device registration + mkfs ----------------------------------------

    /// The registry's handle: lazily brought up, dropped on error so
    /// the next operation re-initializes (which includes the IP reset).
    static EMMC_DEV: Mutex<Option<sdmmc::Emmc>> = Mutex::new(None);

    fn emmc_op<R>(
        f: impl FnOnce(&mut sdmmc::Emmc) -> Result<R, sdmmc::Error>,
    ) -> Result<R, thyra_hal::BusError> {
        let mut guard = EMMC_DEV.lock();
        if guard.is_none() {
            *guard = Some(emmc_up().map_err(|_| thyra_hal::BusError::Timeout)?.0);
        }
        let r = f(guard.as_mut().unwrap()).map_err(|_| thyra_hal::BusError::Timeout);
        if r.is_err() {
            *guard = None;
        }
        r
    }

    fn emmc_read(lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
        emmc_op(|m| m.read_block(lba, buf))
    }

    fn emmc_write(lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
        emmc_op(|m| m.write_block(lba, buf))
    }

    fn emmc_blocks() -> u32 {
        emmc_op(|m| m.capacity_blocks()).unwrap_or(0)
    }

    static EMMC_OPS: thyra_kernel::dev::BlockOps = thyra_kernel::dev::BlockOps {
        read: emmc_read,
        write: emmc_write,
        blocks: emmc_blocks,
    };
    static EMMC_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
        name: "emmc0",
        class: thyra_kernel::dev::Class::Block,
        info: "4 GB eMMC on SDMMC1 (1-bit, 25 MHz)",
        block: Some(&EMMC_OPS),
    };
    static CONSOLE_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
        name: "console",
        class: thyra_kernel::dev::Class::Console,
        info: "USART3 via ST-LINK VCP, 460800 8N1",
        block: None,
    };
    static RNG_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
        name: "rng0",
        class: thyra_kernel::dev::Class::Rng,
        info: "true random number generator",
        block: None,
    };

    /// One-shot: put this board's devices in the registry, then exit.
    #[task(name = "devreg", prio = 1, stack = 2048, on = Placement::core(0))]
    fn devreg(_: usize) {
        for d in [&EMMC_DEVICE, &CONSOLE_DEVICE, &RNG_DEVICE] {
            if !thyra_kernel::dev::register(d) {
                kprintln!("devreg: could not register {}", d.name);
            }
        }
        #[cfg(feature = "board-devices")]
        thyra_kernel::api::set_led_hook(crate::board_cmds::led_hook);
    }

    // ---- peer core lifecycle -----------------------------------------------
    // The gate policy is this board's: the M7 owns whether the M4 runs.
    // `stop` closes the gate and restarts the peer into it; `start`
    // opens it; `restart` cycles a running peer into a fresh kernel.

    fn gate_slot() -> Option<*mut u32> {
        thyra_kernel::ipc::shared_region().map(|base| (base + board::CORE_GATE_OFF) as *mut u32)
    }

    thyra_kernel::command!("core", "core [start|stop|restart]: peer core lifecycle", |args| {
        let Some(gate) = gate_slot() else {
            return kprintln!("no peer core on this target");
        };
        let open = unsafe { core::ptr::read_volatile(gate) } == board::CORE_GATE_RUN;
        match args.trim() {
            "" => kprintln!(
                "gate {}; probe says {}",
                if open { "open (c1 may run)" } else { "held (c1 parked)" },
                match super::probe_peer(1) {
                    Some(thyra_kernel::shell::PeerState::Answering { .. }) => "answering",
                    Some(thyra_kernel::shell::PeerState::Silent) => "silent",
                    None => "n/a",
                }
            ),
            "start" => {
                if open {
                    return kprintln!("gate already open; `core restart` to cycle it");
                }
                unsafe { core::ptr::write_volatile(gate, board::CORE_GATE_RUN) };
                kprintln!("gate opened; c1 boots (banner follows via the log ring)");
            }
            "stop" => {
                unsafe { core::ptr::write_volatile(gate, 0) };
                match super::ctl_ask(crate::comm::OP_RESTART, 0) {
                    Some(r) if r.status == crate::comm::ST_OK => {
                        kprintln!("c1 restarting into a held gate: stopped")
                    }
                    _ => kprintln!("gate held, but c1 did not answer (it stays as it is)"),
                }
            }
            "restart" => {
                unsafe { core::ptr::write_volatile(gate, board::CORE_GATE_RUN) };
                match super::ctl_ask(crate::comm::OP_RESTART, 0) {
                    Some(r) if r.status == crate::comm::ST_OK => {
                        kprintln!("c1 restarting (fresh kernel, gate open)")
                    }
                    _ => kprintln!("c1 did not answer"),
                }
            }
            _ => kprintln!("usage: core [start|stop|restart]"),
        }
    });

    fn sdram_up() {
        static UP: AtomicBool = AtomicBool::new(false);
        if !UP.swap(true, Ordering::AcqRel) {
            // >= 100 us of device power-up: one tick is 10 ms, plenty.
            fmc::init_sdram_bank2(&board::SDRAM_PINS, || thyra_kernel::sched::sleep(1));
            kprintln!(
                "sdram: bank 2 up, {} MB at {:#x} (MT48LC4M32B2, 16-bit, SDCLK 100 MHz)",
                board::SDRAM.len >> 20,
                board::SDRAM.base
            );
        }
    }

    thyra_kernel::command!("sdram", "bring up the FMC SDRAM and pattern-test it", |arg| {
        sdram_up();
        // Quick pass by default: first 64 KB. `sdram full` sweeps all
        // 8 MB, which also spans every row the refresh timer must keep
        // alive (~2 s of bus traffic).
        let len = if arg.trim() == "full" { board::SDRAM.len } else { 0x1_0000 };
        let words = len / 4;
        let base = board::SDRAM.base as *mut u32;
        // Address-tag pattern and its inverse: catches stuck data bits,
        // shorted/open address lines, and aliasing (an address line
        // that does not reach the chip folds the space onto itself,
        // and the tag read back names the alias).
        let mut bad = 0usize;
        let mut first: Option<(usize, u32, u32)> = None;
        for pass in 0..2u32 {
            let xor = if pass == 0 { 0 } else { 0xFFFF_FFFF };
            for i in 0..words {
                // SAFETY: the board tree declares this region as the
                // SDRAM aperture; nothing else lives there.
                unsafe { base.add(i).write_volatile((i as u32) ^ xor) };
            }
            for i in 0..words {
                let want = (i as u32) ^ xor;
                let got = unsafe { base.add(i).read_volatile() };
                if got != want {
                    bad += 1;
                    if first.is_none() {
                        first = Some((i * 4, want, got));
                    }
                }
            }
        }
        match first {
            None => kprintln!("sdram: {words} words x2 passes clean: PASS"),
            Some((off, want, got)) => kprintln!(
                "sdram: {bad} bad words; first at +{off:#x}: wrote {want:#010x}, read {got:#010x}: FAIL"
            ),
        }
    });

    thyra_kernel::command!("gui", "touch demo: thyra-gui widgets on the panel (EXIT ends it)", |_| {
        use thyra_drivers::ft5336;
        use thyra_gui::{ui, Color, Rect, Surface};

        /// DMA2D as the library framebuffer's fill hook: called once
        /// per rectangle, so its debug-build home costs nothing.
        fn dma2d_fill(dst: usize, pitch_px: u32, w: u32, h: u32, c: u16) -> bool {
            dma2d::fill_rgb565(dst, pitch_px, w, h, c)
        }

        use thyra_gui::text::TextRenderer;
        use thyra_gui::ttf::Font;
        use thyra_gui::ui::{ListState, TextBox};

        /// IBM Plex Sans Regular (OFL 1.1; see NOTICE and
        /// gui/assets/OFL.txt). 200 KB of flash buys real typography.
        static PLEX: &[u8] = include_bytes!("../../gui/assets/IBMPlexSans-Regular.ttf");
        /// The glyph cache's pristine image, kept in flash; the live
        /// copy works out of GUI_SRAM (AXI): too big for a stack, and
        /// DTCM could no longer afford it as a static once the shell
        /// stack grew for the filesystem write paths.
        static RENDERER_INIT: TextRenderer = TextRenderer::new();
        const _: () = assert!(core::mem::size_of::<TextRenderer>() <= 0x10000);
        static SEEDED: AtomicBool = AtomicBool::new(false);

        let Some(front) = lcd_up() else {
            return kprintln!("gui: display init failed");
        };
        let Some(font) = Font::parse(PLEX) else {
            return kprintln!("gui: embedded font failed to parse");
        };
        let (w, h) = (board::LCD_WIDTH, board::LCD_HEIGHT);
        let mut bus = i2c4_up();
        if !matches!(ft5336::probe(&mut bus), Ok(true)) {
            return kprintln!("gui: no touch controller");
        }

        // IBM Carbon light, with Carbon's categorical palette for the
        // charts (purple 70, cyan 50, teal 70).
        let theme = ui::Theme::carbon_light();
        const CARBON_BLUE: Color = Color::rgb(0x0F, 0x62, 0xFE);
        const CARBON_PURPLE: Color = Color::rgb(0x69, 0x29, 0xC4);
        const CARBON_CYAN: Color = Color::rgb(0x11, 0x92, 0xE8);
        const CARBON_TEAL: Color = Color::rgb(0x00, 0x5D, 0x5D);
        const CARBON_MAGENTA: Color = Color::rgb(0xEE, 0x53, 0x96);
        let mut state = ui::UiState::new();
        // SAFETY: GUI_SRAM is this renderer's dedicated region (board
        // tree), referenced nowhere else; the shell runs commands one
        // at a time. Seeded by a flash-to-AXI copy, never through the
        // stack (the value is ~50 KiB).
        let renderer = unsafe {
            let p = board::GUI_SRAM.base as *mut TextRenderer;
            if !SEEDED.swap(true, Ordering::AcqRel) {
                core::ptr::copy_nonoverlapping(&RENDERER_INIT, p, 1);
            }
            &mut *p
        };
        let mut pts = [ft5336::Point::default(); ft5336::MAX_TOUCH];
        let mut taps = 0u32;
        let mut tb: TextBox<20> = TextBox::new();
        let mut ls = ListState::new();
        let mut kb_open = false;
        // Pie sprite in the third SDRAM slot; see the blit below.
        const PIE_R: u32 = 52;
        const PIE_D: u32 = 2 * PIE_R + 1;
        // SAFETY: slot 3 of the SDRAM aperture, display path only.
        let mut pie_sprite = unsafe {
            thyra_gui::Rgb565Fb::new((front + 2 * FB_SLOT) as *mut u16, PIE_D, PIE_D)
        };
        let mut pie_sel: Option<u32> = None;
        const ITEMS: [&str; 7] = [
            "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf",
        ];
        // Frame clock for the fps readout (shared with the `now` cmd).
        static TIM_INIT: AtomicBool = AtomicBool::new(false);
        if !TIM_INIT.swap(true, Ordering::AcqRel) {
            tim::micros_init();
        }
        struct Buf([u8; 24], usize);
        impl core::fmt::Write for Buf {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                for &b in s.as_bytes() {
                    if self.1 < self.0.len() {
                        self.0[self.1] = b;
                        self.1 += 1;
                    }
                }
                Ok(())
            }
        }
        let mut fps = 0u32;
        let mut frame_n = 0u32;
        let mut window_us = 0u32;
        let mut t_last = tim::micros();

        // SAFETY: the two framebuffer slots at the base of the SDRAM
        // aperture belong to the display path alone.
        let mut drawing =
            unsafe { thyra_gui::Rgb565Fb::new((front + FB_SLOT) as *mut u16, w, h) };
        drawing.accel_fill = Some(dma2d_fill);
        let mut shown = front;
        // Runs until EXIT; the cap only rescues the shell if the
        // touch path ever dies under it.
        let deadline = timer::ticks().wrapping_add(60_000); // 10 min
        loop {
            if (timer::ticks().wrapping_sub(deadline) as i32) >= 0 {
                break;
            }
            let t_now = tim::micros();
            window_us = window_us.wrapping_add(t_now.wrapping_sub(t_last));
            t_last = t_now;
            frame_n += 1;
            if frame_n == 8 {
                // Rounded average over the window.
                fps = (8_000_000 + window_us / 2) / window_us.max(1);
                frame_n = 0;
                window_us = 0;
            }
            // Touch, oriented per the board tree: the FT5336 sits
            // rotated relative to the panel, so swap first, then
            // mirror whichever axes the tree says.
            let touch = match ft5336::touches(&mut bus, &mut pts) {
                Ok(n) if n > 0 => {
                    let (mut x, mut y) = (pts[0].x as i32, pts[0].y as i32);
                    if board::TOUCH_SWAP_XY != 0 {
                        core::mem::swap(&mut x, &mut y);
                    }
                    if board::TOUCH_FLIP_X != 0 {
                        x = w as i32 - 1 - x;
                    }
                    if board::TOUCH_FLIP_Y != 0 {
                        y = h as i32 - 1 - y;
                    }
                    Some((x, y))
                }
                Ok(_) => None,
                Err(e) => return kprintln!("gui: touch bus error {e:?}"),
            };
            let fb_base = drawing.base_addr();
            let mut f = state.frame_with_font(&mut drawing, touch, renderer, font);
            f.surf.fill_rect(Rect::new(0, 0, w, h), theme.background);
            f.label(12, 2, "ThyraOS", 26, theme.accent);
            f.label(12, 34, "rasterized on the M7", 13, theme.text);
            {
                use core::fmt::Write;
                let mut b = Buf([0; 24], 0);
                let _ = write!(b, "{fps} fps");
                let s = core::str::from_utf8(&b.0[..b.1]).unwrap_or("?");
                let tw = f.text_w(s, 14);
                f.label(w as i32 - 12 - tw as i32, 12, s, 14, theme.accent);
            }

            // Text box; tapping it opens the on-screen keyboard.
            if f.textbox(Rect::new(12, 58, 210, 30), &tb, kb_open, &theme) {
                kb_open = true;
            }

            // List: selection feeds the pie below.
            f.list(Rect::new(250, 40, 218, 100), &ITEMS, &mut ls, 25, &theme);
            let sel = ls.selected.unwrap_or(0) as u32;

            // Line chart: two sines sliding at different speeds (a
            // 1/256-turn step every 2 and every 7 ticks), so their
            // crossings drift: interference on a 2.1-inch stage.
            let t = timer::ticks();
            let mut wave_a = [0i32; 48];
            let mut wave_b = [0i32; 48];
            for i in 0..48u32 {
                wave_a[i as usize] = ui::sin_turn(i * 8 + t / 2);
                wave_b[i as usize] = ui::sin_turn(i * 8 + t / 7);
            }
            f.line_chart(
                Rect::new(12, 118, 210, 88),
                &[(&wave_a, CARBON_BLUE), (&wave_b, CARBON_MAGENTA)],
                &theme,
            );

            // Pie: rendered into an offscreen sprite only when the
            // selection changes (it is the priciest draw at ~7 ms),
            // DMA2D-blitted into the frame otherwise.
            if pie_sel != Some(sel) {
                pie_sprite.fill_rect(
                    Rect::new(0, 0, PIE_D, PIE_D),
                    theme.background,
                );
                ui::draw_pie(
                    &mut pie_sprite,
                    PIE_R as i32,
                    PIE_R as i32,
                    PIE_R,
                    &[(2 + sel, CARBON_PURPLE), (3, CARBON_CYAN), (4, CARBON_TEAL)],
                );
                pie_sel = Some(sel);
            }
            let pie_dst = fb_base + ((200 - PIE_R as usize) * w as usize + (330 - PIE_R as usize)) * 2;
            dma2d::copy_rgb565(pie_sprite.base_addr(), PIE_D, pie_dst, w, PIE_D, PIE_D);

            let quit = f.button(Rect::new(12, h as i32 - 52, 100, 40), "EXIT", &theme);

            // Keyboard overlay on top of the lower half while open.
            if kb_open {
                let before = tb.as_str().len();
                if f.keyboard(Rect::new(110, 116, 358, 150), &mut tb, &theme) {
                    kb_open = false;
                }
                if tb.as_str().len() != before {
                    taps += 1;
                }
            }

            if let Some((x, y)) = f.touch() {
                f.surf.fill_rect(Rect::new(x - 3, y - 3, 7, 7), Color::MAGENTA);
            }

            // Flip: show what was just drawn, then WAIT until the
            // vblank consumed it before touching the other buffer:
            // it is still being scanned until then, and painting it
            // early is exactly the flicker this loop once had. The
            // wait also paces the loop to the panel's refresh.
            let drawn = drawing.base_addr();
            ltdc::set_framebuffer(drawn);
            ltdc::wait_flip(sched::yield_now);
            // SAFETY: `shown` is the other framebuffer slot, now
            // provably off-screen.
            unsafe { drawing.set_base(shown as *mut u16) };
            shown = drawn;
            if quit {
                break;
            }
        }
        ltdc::set_framebuffer(front);
        kprintln!(
            "gui: {taps} key tap(s), textbox \"{}\", selected {:?}: {}",
            tb.as_str(),
            ls.selected,
            if taps > 0 { "PASS" } else { "ran; no taps seen" }
        );
    });

    thyra_kernel::command!("touch", "poll the FT5336: prints touches for 10 s", |_| {
        use thyra_drivers::ft5336;
        let mut bus = i2c4_up();
        match ft5336::probe(&mut bus) {
            Err(e) => return kprintln!("touch: bus error {e:?}: FAIL"),
            Ok(false) => return kprintln!("touch: chip id mismatch at {:#04x}: FAIL", ft5336::ADDR),
            Ok(true) => kprintln!("touch: FT5336 answered with its id; touch the glass..."),
        }
        let mut pts = [ft5336::Point::default(); ft5336::MAX_TOUCH];
        let mut last = 0usize;
        let mut seen = 0u32;
        let deadline = timer::ticks().wrapping_add(1000); // 10 s
        while (timer::ticks().wrapping_sub(deadline) as i32) < 0 {
            match ft5336::touches(&mut bus, &mut pts) {
                Ok(n) => {
                    if n != last {
                        if n > 0 {
                            seen += 1;
                            for p in pts.iter().take(n) {
                                kprintln!("  {n} down: ({}, {})", p.x, p.y);
                            }
                        }
                        last = n;
                    }
                }
                Err(e) => return kprintln!("touch: bus error mid-poll {e:?}: FAIL"),
            }
            sched::sleep(3);
        }
        kprintln!(
            "touch: {seen} touch event(s) in 10 s: {}",
            if seen > 0 { "PASS" } else { "no finger seen (id PASS, contact unproven)" }
        );
    });

    /// Front framebuffer at the base of SDRAM, back buffer one
    /// 256 KB slot up (a 480x272 RGB565 frame is 255 KB).
    const FB_SLOT: usize = 0x4_0000;

    /// SDRAM + panel up once; returns the front framebuffer address,
    /// or None if the pixel PLL never locked.
    fn lcd_up() -> Option<usize> {
        static UP: AtomicBool = AtomicBool::new(false);
        sdram_up();
        let fb = board::SDRAM.base;
        let (w, h) = (board::LCD_WIDTH, board::LCD_HEIGHT);
        if !UP.swap(true, Ordering::AcqRel) {
            let t = ltdc::Timings {
                width: w,
                height: h,
                hsync: board::LCD_HSYNC,
                hbp: board::LCD_HBP,
                hfp: board::LCD_HFP,
                vsync: board::LCD_VSYNC,
                vbp: board::LCD_VBP,
                vfp: board::LCD_VFP,
            };
            // Blank the framebuffer BEFORE scan-out starts, or one
            // frame of SDRAM power-up noise flashes on the glass.
            for i in 0..(w * h) as usize {
                unsafe { (fb as *mut u16).add(i).write_volatile(0) };
            }
            if !ltdc::init_rgb565(&board::LTDC_PINS, board::LCD_DISP, &t, fb) {
                UP.store(false, Ordering::Release);
                return None;
            }
        }
        Some(fb)
    }

    thyra_kernel::command!("lcd", "light the panel: DMA2D color bars + scan check", |_| {
        let (w, h) = (board::LCD_WIDTH, board::LCD_HEIGHT);
        let Some(fb) = lcd_up() else {
            return kprintln!("lcd: PLL3 never locked: FAIL");
        };
        // The demo may have flipped to the back buffer; come home.
        ltdc::set_framebuffer(fb);
        // Classic eight bars, painted by the blitter.
        const BARS: [u16; 8] = [
            0xFFFF, 0xFFE0, 0x07FF, 0x07E0, 0xF81F, 0xF800, 0x001F, 0x0000,
        ];
        let bar = w / 8;
        let mut blit_ok = true;
        for (i, c) in BARS.iter().enumerate() {
            blit_ok &= dma2d::fill_rgb565(fb + i * bar as usize * 2, w, bar, h, *c);
        }
        // The proof without eyes: the raster line counter must move
        // between two samples a tick apart, and the FIFO must not
        // have underrun (SDRAM keeping up with scan-out).
        let a = ltdc::line_counter();
        thyra_kernel::sched::sleep(1);
        let b = ltdc::line_counter();
        let scanning = a != b;
        let under = ltdc::underrun();
        kprintln!(
            "lcd: bars {}, scan {a}->{b} {}, underrun {}: {}",
            if blit_ok { "drawn" } else { "DMA2D timeout" },
            if scanning { "moving" } else { "STUCK" },
            under,
            if blit_ok && scanning && !under { "PASS" } else { "FAIL" }
        );
    });

    thyra_kernel::command!("flashid", "JEDEC id of the QSPI NOR flash", |_| {
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            for p in [board::QSPI_CLK, board::QSPI_NCS, board::QSPI_BK1_IO0, board::QSPI_BK1_IO1] {
                let pin = gpio::Pin::from_ref(p);
                pin.very_high_speed(); // same slew requirement as the eMMC CK
                pin.into_alternate(p.af);
            }
        }
        let mut id = [0u8; 3];
        if !quadspi::read_command(0x9E, &mut id) {
            return kprintln!("qspi: no response");
        }
        let vendor = match id[0] {
            0x20 => " (Micron)",
            0xC2 => " (Macronix)",
            0xEF => " (Winbond)",
            _ => "",
        };
        // 00 or FF means a floating bus, not a device.
        let plausible = id[0] != 0x00 && id[0] != 0xFF;
        kprintln!(
            "jedec id {:02x} {:02x} {:02x}{vendor}; a real device answered: {}",
            id[0],
            id[1],
            id[2],
            if plausible { "PASS" } else { "FAIL" }
        );
    });

    /// Route MDIO/MDC once and hand out the station-management bus.
    fn mdio_up() -> eth::Mdio {
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            for p in [board::ETH_MDIO, board::ETH_MDC] {
                gpio::Pin::from_ref(p).into_alternate(p.af);
            }
        }
        eth::Mdio::new()
    }

    thyra_kernel::command!("eth", "PHY over MDIO: id, link, negotiated mode", |_| {
        use thyra_drivers::phy;
        let mut mdio = mdio_up();
        let Some(addr) = phy::find(&mut mdio, board::ETH_PHY_ADDR) else {
            return kprintln!("eth: no PHY answered on MDIO addresses 0..31: FAIL");
        };
        let (id1, id2) = phy::id(&mut mdio, addr);
        kprintln!(
            "phy addr {addr}, id {id1:04x}:{id2:04x}{} rev {}",
            phy::known_name(id1, id2),
            id2 & 0xF
        );

        // Autonegotiation restarts on plug-in; give it a moment when it
        // is still running (a full negotiation takes ~2 s from cold).
        for _ in 0..30 {
            if phy::bmsr(&mut mdio, addr) & phy::BMSR_ANEG_DONE != 0 {
                break;
            }
            sched::sleep_ms(100);
        }
        // The link bit latches low across drops; read again for now.
        let bmsr = phy::bmsr(&mut mdio, addr);
        if bmsr & phy::BMSR_REMOTE_FAULT != 0 {
            kprintln!("link partner reports remote fault");
        }
        if bmsr & phy::BMSR_LINK == 0 {
            return kprintln!("no link (bmsr {bmsr:04x}); is the cable in? FAIL");
        }
        if bmsr & phy::BMSR_ANEG_DONE == 0 {
            return kprintln!("link up, autonegotiation still running (bmsr {bmsr:04x})");
        }
        let (speed100, full_duplex) = phy::negotiated(&mut mdio, addr);
        kprintln!(
            "link up, {} Mb/s {} duplex: PASS",
            if speed100 { 100 } else { 10 },
            if full_duplex { "full" } else { "half" }
        );
    });
}
