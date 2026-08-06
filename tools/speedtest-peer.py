#!/usr/bin/env python3
"""UDP peer for the board's `speedtest` shell command.

Run on any host on the board's LAN:

    python3 tools/speedtest-peer.py <board-ip>

Protocol (all UDP):
- control, port 9900 (UDP): the board sends `TXRESET` (zero the
  upload counters; reply `OK`), `TXSTAT` (reply `STAT <packets>
  <bytes>`), or `TCPDOWN` (connect to the board's TCP port 9904 and
  push a stream for three seconds).
- upload sink, port 9901 (UDP): the board's TX flood lands here and
  is only counted.

The download leg is TCP on purpose: sustained wireless-to-wired UDP
died in this LAN after a handful of packets, while TCP streams pass.

The startup ping seeds both ARP caches: macOS in particular answers a
ping instantly but is unreliable about answering bare ARP requests
from unknown devices. Until the first control request arrives, the
peer also sends `HELLO` (from the control socket) and `SINK` (from
the sink socket) to the board: stateful host firewalls only pass the
board's packets as replies on flows this host opened first.
"""

import socket
import subprocess
import sys
import threading
import time

BOARD = sys.argv[1] if len(sys.argv) > 1 else None
CTL_PORT, SINK_PORT, BOARD_DATA_PORT = 9900, 9901, 9902

if BOARD:
    subprocess.run(["ping", "-c", "1", "-W", "2", BOARD],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

ctl = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
ctl.bind(("0.0.0.0", CTL_PORT))
sink = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sink.bind(("0.0.0.0", SINK_PORT))
sink.setblocking(False)
sink.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)

rx_packets = rx_bytes = 0
serving = False
last_seed = 0.0
last_report = time.monotonic()
last_seen = 0
print(f"speedtest peer up: ctl :{CTL_PORT}, sink :{SINK_PORT}", flush=True)

def drain_sink():
    global rx_packets, rx_bytes
    while True:
        try:
            d, _ = sink.recvfrom(2048)
        except BlockingIOError:
            return
        rx_packets += 1
        rx_bytes += len(d)

while True:
    if time.monotonic() - last_report > 1.0:
        if rx_packets != last_seen:
            print(f"  sink: {rx_packets} packets so far", flush=True)
            last_seen = rx_packets
        last_report = time.monotonic()
    if BOARD and not serving and time.monotonic() - last_seed > 0.5:
        ctl.sendto(b"HELLO", (BOARD, CTL_PORT))
        sink.sendto(b"SINK", (BOARD, BOARD_DATA_PORT))
        last_seed = time.monotonic()
    ctl.settimeout(0.05)
    try:
        msg, addr = ctl.recvfrom(256)
    except socket.timeout:
        drain_sink()
        continue
    serving = True
    drain_sink()
    text = msg.decode("ascii", "replace").strip()
    if text == "TXRESET":
        rx_packets = rx_bytes = 0
        ctl.sendto(b"OK", addr)
        print("upload test armed", flush=True)
    elif text == "TXSTAT":
        drain_sink()
        ctl.sendto(f"STAT {rx_packets} {rx_bytes}".encode(), addr)
        print(f"upload: {rx_packets} packets, {rx_bytes} bytes received", flush=True)
    elif text == "TCPDOWN":
        def tcp_push(board_ip):
            try:
                c = socket.create_connection((board_ip, 9904), timeout=6)
                c.settimeout(3)
                chunk = b"D" * 1400
                sent = 0
                end = time.monotonic() + 3
                while time.monotonic() < end:
                    try:
                        c.send(chunk)
                        sent += len(chunk)
                    except (socket.timeout, OSError):
                        break
                c.close()
                print(f"tcp push: {sent} bytes offered", flush=True)
            except Exception as e:
                print(f"tcp push failed: {e}", flush=True)
        threading.Thread(target=tcp_push, args=(addr[0],), daemon=True).start()
        print("tcp push starting", flush=True)
