#!/usr/bin/env python3
"""The far end of the board's CAN bus, from a laptop with a CANalyst-II
class USB adapter (python-can's `canalystii` backend over libusb; no
driver to install):

    python3 canpeer.py listen [--secs N]        print every frame
    python3 canpeer.py send ID HEXBYTES         one frame
    python3 canpeer.py echo [--count N]         send ID 0x123 frames, expect
                                                the board's echo on 0x321

Options: --channel N (the adapter's channel: its socket labelled CAN1 is 0, default 0), --bitrate BPS
(default 500000). Install: python3 -m pip install --user python-can
canalystii pyusb; brew install libusb.
"""
import argparse, sys, time
import can

def open_bus(a):
    return can.Bus(interface="canalystii", channel=a.channel, bitrate=a.bitrate)

def show(m):
    kind = "ext" if m.is_extended_id else "std"
    # The CANalyst backend pads the data to 8 bytes; the DLC is the truth.
    print(f"  {m.timestamp:12.3f}  id {m.arbitration_id:#05x} {kind} len {m.dlc}  {bytes(m.data[:m.dlc]).hex(' ')}" + ("  remote" if m.is_remote_frame else ""))

def listen(a):
    bus = open_bus(a); end = time.time() + a.secs; n = 0
    print(f"listening on channel {a.channel} at {a.bitrate} bit/s for {a.secs} s")
    while time.time() < end:
        m = bus.recv(timeout=0.2)
        if m: n += 1; show(m)
    print(f"{n} frames"); bus.shutdown(); return 0

def send(a):
    bus = open_bus(a); ident = int(a.id, 0); data = bytes.fromhex(a.hex.replace(":", "").replace(" ", "")) if a.hex else b""
    bus.send(can.Message(arbitration_id=ident, data=data, is_extended_id=ident > 0x7FF)); print(f"sent id {ident:#05x} {data.hex(' ')}"); bus.shutdown(); return 0

def echo(a):
    bus = open_bus(a); ok = 0; heard = 0
    for i in range(a.count):
        payload = bytes([i & 0xFF, 0x55, 0xAA, i >> 8 & 0xFF])
        bus.send(can.Message(arbitration_id=0x123, data=payload, is_extended_id=False))
        t0 = time.time(); got = None
        while time.time() - t0 < 0.5:
            m = bus.recv(timeout=0.1)
            if m and m.arbitration_id == 0x321 and bytes(m.data[:m.dlc]) == payload: got = m; break
            if m: heard += 1
        if got: ok += 1
        else: print(f"  frame {i}: no echo")
        time.sleep(0.05)
    print(f"echo: {ok} of {a.count} came back; {heard} other frames heard"); bus.shutdown(); return 0 if ok == a.count else 1

p = argparse.ArgumentParser(); p.add_argument("--channel", type=int, default=0); p.add_argument("--bitrate", type=int, default=500000)
sub = p.add_subparsers(dest="cmd", required=True)
l = sub.add_parser("listen"); l.add_argument("--secs", type=float, default=5)
s = sub.add_parser("send"); s.add_argument("id"); s.add_argument("hex", nargs="?", default="")
e = sub.add_parser("echo"); e.add_argument("--count", type=int, default=20)
a = p.parse_args()
try:
    sys.exit({"listen": listen, "send": send, "echo": echo}[a.cmd](a))
except can.CanError as err:
    print(f"CAN error: {err}"); sys.exit(2)
