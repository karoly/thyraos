# CAN from the laptop

`canpeer.py` is the far end of the board's CAN bus, for a CANalyst-II
class USB adapter (the common AliExpress "USBCAN-II"; it identifies as
"Chuangxin Tech USBCAN/CANalyst-II"). No driver to install:
python-can's `canalystii` backend talks to it over libusb.

```sh
brew install libusb
python3 -m pip install --user python-can canalystii pyusb
python3 tools/can/canpeer.py listen --secs 5      # the board's heartbeats on 0x321
python3 tools/can/canpeer.py echo --count 50      # 0x123 in, 0x321 back
python3 tools/can/canpeer.py send 0x123 "de ad be ef"
```

The adapter's socket labelled CAN1 is channel 0 here (the default);
CAN_H to the board's CAN_H, CAN_L to CAN_L, 500 kbit/s. The backend pads
every frame's data to 8 bytes; the DLC says how many are real. The
adapter is classic CAN only, so it cannot prove the block's FD frames.

On the board, the demo image (`cargo xtask build mcxn --board-app
--release`) heartbeats and echoes by itself; any image has the `can`
shell command (`can up 500000`, `can send 321 de ad`, `can recv`,
`can stat`).
