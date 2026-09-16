//! `npu-demo model`: the model as a file. `pack` builds `model.bin`
//! from a model directory (the compiler's program and weights, the
//! trainer's `model.json`); `put` sends it to the board's `/model`,
//! chunk by chunk with an acknowledgement each; `remove` deletes it so
//! the board falls back to the model built into its image.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::path::Path;
use std::time::Duration;

use thyra_npu_demo_wire::model_file as mf;

use crate::stream::Model;

pub fn pack(dir: &Path, out: &Path, scratch: u32) -> i32 {
    let model = match Model::load(&dir.join("model.json")) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let (program, weights) = match (std::fs::read(dir.join("program.bin")), std::fs::read(dir.join("weights.bin"))) {
        (Ok(p), Ok(w)) => (p, w),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("{}: {e}", dir.display());
            return 1;
        }
    };
    let h = mf::Header { window: model.window as u16, classes: 4, program_len: program.len() as u32, weights_len: weights.len() as u32, scratch };
    let mut file = vec![0u8; mf::HEADER_LEN];
    h.encode(&mut file).unwrap();
    file.extend_from_slice(&program);
    file.extend_from_slice(&weights);
    if let Err(e) = std::fs::write(out, &file) {
        eprintln!("{}: {e}", out.display());
        return 1;
    }
    println!("{}: {} bytes (window {}, program {}, weights {}, scratch {scratch})", out.display(), file.len(), h.window, h.program_len, h.weights_len);
    0
}

fn exchange(sock: &UdpSocket, to: SocketAddrV4, datagram: &[u8]) -> Result<mf::Ack, String> {
    let mut rx = [0u8; 64];
    for attempt in 0..4 {
        sock.send_to(datagram, to).map_err(|e| format!("send: {e}"))?;
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            if let Ok((n, _)) = sock.recv_from(&mut rx) {
                if let Some(a) = mf::Ack::decode(&rx[..n]) {
                    return Ok(a);
                }
            }
        }
        if attempt < 3 {
            eprintln!("  no ack, sending again");
        }
    }
    Err("the board did not answer".to_string())
}

pub fn put(board: Ipv4Addr, file: &Path) -> i32 {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{}: {e}", file.display());
            return 1;
        }
    };
    let Some(h) = mf::Header::decode(&bytes) else {
        eprintln!("{}: not a model file", file.display());
        return 1;
    };
    if h.file_len() != bytes.len() {
        eprintln!("{}: the header says {} bytes, the file has {}", file.display(), h.file_len(), bytes.len());
        return 1;
    }
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).expect("udp socket");
    sock.set_read_timeout(Some(Duration::from_millis(50))).ok();
    let to = SocketAddrV4::new(board, mf::PORT);
    let mut datagram = vec![0u8; mf::UPLOAD_HEADER_LEN + mf::CHUNK_MAX];
    let started = std::time::Instant::now();
    for (i, chunk) in bytes.chunks(mf::CHUNK_MAX).enumerate() {
        let u = mf::Upload { kind: mf::KIND_CHUNK, offset: (i * mf::CHUNK_MAX) as u32, total: bytes.len() as u32, sum: 0 };
        u.encode(&mut datagram).unwrap();
        datagram[mf::UPLOAD_HEADER_LEN..mf::UPLOAD_HEADER_LEN + chunk.len()].copy_from_slice(chunk);
        match exchange(&sock, to, &datagram[..mf::UPLOAD_HEADER_LEN + chunk.len()]) {
            Ok(a) if a.status == mf::OK => {}
            Ok(a) => {
                eprintln!("chunk at {}: the board answered status {} (expects offset {})", u.offset, a.status, a.expected);
                return 1;
            }
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    }
    let c = mf::Upload { kind: mf::KIND_COMMIT, offset: 0, total: bytes.len() as u32, sum: mf::checksum(&bytes) };
    let n = c.encode(&mut datagram).unwrap();
    match exchange(&sock, to, &datagram[..n]) {
        Ok(a) if a.status == mf::OK => {
            println!("{} bytes to {board}:/model in {} ms; the board reloads it before its next window", bytes.len(), started.elapsed().as_millis());
            0
        }
        Ok(a) => {
            eprintln!("commit: the board answered status {}", a.status);
            1
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

pub fn remove(board: Ipv4Addr) -> i32 {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).expect("udp socket");
    sock.set_read_timeout(Some(Duration::from_millis(50))).ok();
    let mut datagram = [0u8; mf::UPLOAD_HEADER_LEN];
    let n = (mf::Upload { kind: mf::KIND_REMOVE, offset: 0, total: 0, sum: 0 }).encode(&mut datagram).unwrap();
    match exchange(&sock, SocketAddrV4::new(board, mf::PORT), &datagram[..n]) {
        Ok(a) if a.status == mf::OK => {
            println!("{board}:/model removed; the board goes back to its built-in model");
            0
        }
        Ok(a) => {
            eprintln!("the board answered status {}", a.status);
            1
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}
