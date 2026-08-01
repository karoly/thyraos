#!/usr/bin/env bash
# Builds disco-bridge.bin: CM7 bridge at bank 1 (0x0800_0000), 0xFF padding
# to 1 MiB, CM4 parking stub at bank 2 (0x0810_0000). Drag-and-drop the
# result onto the DIS_H745I mass-storage drive to flash both banks.
set -euo pipefail
cd "$(dirname "$0")"

cargo build --release

OBJCOPY=$(find ~/.rustup -name llvm-objcopy | head -1)
T=target/thumbv7em-none-eabi/release

"$OBJCOPY" -O binary "$T/bridge-cm7" bridge-cm7.bin
"$OBJCOPY" -O binary "$T/park-cm4" park-cm4.bin

# 0xFF padding = erased flash, so the gap programs as a no-op.
python3 - <<'EOF'
cm7 = open("bridge-cm7.bin", "rb").read()
cm4 = open("park-cm4.bin", "rb").read()
assert len(cm7) <= 0x100000, "CM7 image exceeds flash bank 1"
open("disco-bridge.bin", "wb").write(cm7 + b"\xff" * (0x100000 - len(cm7)) + cm4)
EOF
rm bridge-cm7.bin park-cm4.bin

ls -la disco-bridge.bin
echo "OK — copy disco-bridge.bin onto the DIS_H745I drive"
