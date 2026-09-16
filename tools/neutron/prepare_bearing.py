# Turn the bearing dataset (Zenodo record 8241764, "Bearing database,
# Evaluation of isolated cases", CC-BY 4.0) into the demo's record
# format: one float32 file per record and channel, decimated from 40 kHz
# to the rate the demo streams at, and a plain-text manifest that the
# trainer (train_vib.py) and the host tool (tools/npu-demo) both read.
# Runs inside the tfgen image with the .mat files at /data:
#
#   python3 prepare_bearing.py /data /work/bearing [RATE_HZ]
#
# The manifest, `manifest.txt`: a first line `rate_hz N`, then one line
# per record, `file class held_out label`, where class is the wire's
# number (0 normal, 1 outer race, 2 inner race, 3 rolling element),
# held_out is 0 or 1, and label is the record's name. Held out are the
# third healthy replica and the third fault depth of every component,
# so the test is a recording the training never saw.
import glob, os, re, sys
import numpy as np
from scipy import io, signal

src, out = sys.argv[1], sys.argv[2]
rate = int(sys.argv[3]) if len(sys.argv) > 3 else 5000
CLASS = {"EE": 0, "OR": 1, "IR": 2, "RE": 3}
os.makedirs(out, exist_ok=True)
lines = [f"rate_hz {rate}"]
for path in sorted(glob.glob(os.path.join(src, "*.mat"))):
    name = os.path.basename(path)[:-4]
    m = re.match(r"(\d+)_(\d+)_S(\d)_(\w\w)_F(\d)_R(\d)", name)
    if not m:
        continue
    comp, level, rep = m.group(4), int(m.group(5)), int(m.group(6))
    mat = io.loadmat(path)
    fs = int(np.squeeze(mat["Fs"])) if "Fs" in mat else 40000
    q = fs // rate
    held = (level == 0 and rep == 3) or (level == 3)
    for rod in ("Rod_1", "Rod_2", "Rod_3"):
        if rod not in mat:
            continue
        x = np.asarray(mat[rod], np.float64).reshape(-1)
        y = signal.decimate(x, q, ftype="fir", zero_phase=True).astype(np.float32)
        fname = f"{name}_{rod}.f32"
        y.tofile(os.path.join(out, fname))
        lines.append(f"{fname} {CLASS[comp]} {int(held)} {name}_{rod}")
        print(f"{fname}: {len(x)} samples at {fs} Hz -> {len(y)} at {rate} Hz, rms {y.std():.3f}, range {y.min():.2f}..{y.max():.2f}")
open(os.path.join(out, "manifest.txt"), "w").write("\n".join(lines) + "\n")
print(f"wrote {len(lines) - 1} records to {out}/manifest.txt")
