# Train the NPU demo's classifier on the prepared bearing dataset
# (prepare_bearing.py's manifest) and write it as a fully int8 TFLite
# model for the Neutron compiler, plus the numbers the board and the
# host need. Runs inside the tfgen image (TF 2.16, raw tf functions
# because Keras 3 breaks the converter):
#
#   python3 train_vib.py /work/bearing /work/vib.tflite [W] [split] [epochs] [net]
#
# net: "base" (8, 16, 32 channels, kernels of 8) or "wide" (16, 32, 64
# channels, kernels of 16, no gain augmentation).
#
# split: "record" (default) holds out the records the manifest marks;
# "random" holds out a quarter of the windows, which leaks records into
# training and is only a ceiling. The cut is the one
# tools/npu-demo/src/dataset.rs uses: W samples, the window's mean
# removed, half-overlapping for training, non-overlapping held out.
import os, sys, json
import numpy as np
import tensorflow as tf

root = sys.argv[1]
out = sys.argv[2]
W = int(sys.argv[3]) if len(sys.argv) > 3 else 480
SPLIT = sys.argv[4] if len(sys.argv) > 4 else "record"
EPOCHS = int(sys.argv[5]) if len(sys.argv) > 5 else 40
NET = sys.argv[6] if len(sys.argv) > 6 else "base"
np.random.seed(1)
tf.random.set_seed(1)

lines = open(os.path.join(root, "manifest.txt")).read().split("\n")
RATE = int(lines[0].split()[1])
train_x, train_y, held_x, held_y = [], [], [], []
for line in lines[1:]:
    f = line.split()
    if len(f) != 4:
        continue
    s = np.fromfile(os.path.join(root, f[0]), np.float32)
    c, held = int(f[1]), f[2] == "1"
    if SPLIT == "random":
        held = False
    step = W if held else W // 2
    for start in range(0, len(s) - W + 1, step):
        win = s[start : start + W]
        win = win - win.mean()
        if SPLIT == "random":
            held = np.random.rand() < 0.25
        (held_x if held else train_x).append(win)
        (held_y if held else train_y).append(c)
train_x = np.stack(train_x)[..., None]
held_x = np.stack(held_x)[..., None]
train_y = np.array(train_y)
held_y = np.array(held_y)
print(f"rate {RATE} Hz, W {W}: train {train_x.shape}, held out {held_x.shape}, classes {np.bincount(train_y)} / {np.bincount(held_y)}")

# The input's fixed 8-bit domain, chosen from the training data so the
# 99.9th percentile of the signal lands near 100 of 127; the host
# quantizes with the same number, which rides in the .json.
SCALE = float(np.percentile(np.abs(train_x), 99.9) / 100.0)
ZERO = 0


def quantize(x):
    return np.clip(np.round(x / SCALE) + ZERO, -128, 127).astype(np.float32)


train_q = quantize(train_x)
held_q = quantize(held_x)

# A small 1-D network as 2-D ops over a 1 by W by 1 image, which is what
# the accelerator runs: three convolutions with stride, a global average,
# a fully connected head.
def conv(name, cin, cout, k):
    w = tf.Variable(tf.random.truncated_normal([1, k, cin, cout], stddev=np.sqrt(2.0 / (k * cin))), name=name + "_w")
    b = tf.Variable(tf.zeros([cout]), name=name + "_b")
    return w, b


if NET == "wide":
    layers = [conv("c1", 1, 16, 16), conv("c2", 16, 32, 16), conv("c3", 32, 64, 16)]
else:
    layers = [conv("c1", 1, 8, 8), conv("c2", 8, 16, 8), conv("c3", 16, 32, 8)]
LAST = layers[-1][0].shape[-1]
fw = tf.Variable(tf.random.truncated_normal([LAST, 4], stddev=0.25), name="f_w")
fb = tf.Variable(tf.zeros([4]), name="f_b")
variables = [v for l in layers for v in l] + [fw, fb]


def forward(x):
    # x: [n, 1, W, 1] in the 8-bit domain; scale it into unit range first.
    h = x / 128.0
    for w, b in layers:
        h = tf.nn.relu(tf.nn.bias_add(tf.nn.conv2d(h, w, strides=[1, 1, 4, 1], padding="SAME"), b))
    h = tf.reduce_mean(h, axis=[1, 2])
    return tf.matmul(h, fw) + fb


# Adam by hand, so nothing here touches Keras.
m_t = [tf.Variable(tf.zeros_like(v)) for v in variables]
v_t = [tf.Variable(tf.zeros_like(v)) for v in variables]
step = tf.Variable(0.0)


def adam(grads, lr=1e-3, b1=0.9, b2=0.999, eps=1e-7):
    step.assign_add(1.0)
    for g, v, m, s in zip(grads, variables, m_t, v_t):
        m.assign(b1 * m + (1 - b1) * g)
        s.assign(b2 * s + (1 - b2) * g * g)
        mh = m / (1 - b1**step)
        sh = s / (1 - b2**step)
        v.assign_sub(lr * mh / (tf.sqrt(sh) + eps))


def predict(q):
    # In batches: the whole set at once is gigabytes of activations.
    out = []
    for i in range(0, len(q), 512):
        out.append(tf.argmax(forward(tf.constant(q[i : i + 512, None, :, :])), axis=1).numpy())
    return np.concatenate(out)


# An exponential average of the weights, kept over the last third of the
# epochs and exported instead of the last step: held-out accuracy on
# unseen records swings several points from epoch to epoch otherwise.
ema = [tf.Variable(v) for v in variables]
ema_started = False


def ema_update(decay=0.999):
    for e, v in zip(ema, variables):
        e.assign(decay * e + (1 - decay) * v)


x_all = tf.constant(train_q[:, None, :, :])
y_all = tf.constant(train_y)
n = len(train_y)
for epoch in range(EPOCHS):
    # A tenth of the learning rate for the last third: the held-out
    # accuracy otherwise swings by several points from epoch to epoch.
    lr = 1e-3 if epoch < EPOCHS * 2 // 3 else 1e-4
    perm = np.random.permutation(n)
    loss_sum = 0.0
    for i in range(0, n, 64):
        b = perm[i : i + 64]
        xb = tf.gather(x_all, b)
        # Augment: random gain and a little noise, so a window's amplitude
        # alone does not decide the class.
        gain = tf.random.uniform([len(b), 1, 1, 1], 0.8, 1.2) if NET == "base" else 1.0
        xb = xb * gain + tf.random.normal(tf.shape(xb), stddev=1.0)
        with tf.GradientTape() as tape:
            logits = forward(xb)
            loss = tf.reduce_mean(tf.nn.sparse_softmax_cross_entropy_with_logits(labels=tf.gather(y_all, b), logits=logits))
        adam(tape.gradient(loss, variables), lr=lr)
        loss_sum += float(loss) * len(b)
        if epoch >= EPOCHS * 2 // 3:
            if not ema_started:
                for e, v in zip(ema, variables):
                    e.assign(v)
                ema_started = True
            ema_update()
    if epoch % 5 == 4 or epoch == EPOCHS - 1:
        pred = predict(held_q)
        tpred = predict(train_q)
        print(f"epoch {epoch + 1}: loss {loss_sum / n:.3f}, train accuracy {np.mean(tpred == train_y):.3f}, held-out accuracy {np.mean(pred == held_y):.3f}")


if ema_started:
    for e, v in zip(ema, variables):
        v.assign(e)
    print(f"averaged weights: train accuracy {np.mean(predict(train_q) == train_y):.3f}, held-out accuracy {np.mean(predict(held_q) == held_y):.3f}")


@tf.function(input_signature=[tf.TensorSpec([1, 1, W, 1], tf.float32)])
def f(x):
    return forward(x)


def rep():
    for i in np.random.permutation(len(train_q))[:200]:
        yield [train_q[i][None, None, :, :]]


c = tf.lite.TFLiteConverter.from_concrete_functions([f.get_concrete_function()])
c.optimizations = [tf.lite.Optimize.DEFAULT]
c.representative_dataset = rep
c.target_spec.supported_ops = [tf.lite.OpsSet.TFLITE_BUILTINS_INT8]
c.inference_input_type = tf.int8
c.inference_output_type = tf.int8
blob = c.convert()
open(out, "wb").write(blob)

# The quantized model's own accuracy on the held-out set, per class, and
# the input quantization the wire header carries.
interp = tf.lite.Interpreter(model_content=blob)
interp.allocate_tensors()
inp = interp.get_input_details()[0]
outd = interp.get_output_details()[0]
in_scale, in_zero = inp["quantization"]
conf = np.zeros((4, 4), int)
scores = []
for x, y in zip(held_q, held_y):
    q = np.clip(np.round(x / in_scale) + in_zero, -128, 127).astype(np.int8)
    interp.set_tensor(inp["index"], q[None, None, :, :])
    interp.invoke()
    o = interp.get_tensor(outd["index"])[0]
    scores.append(o)
    conf[y, np.argmax(o)] += 1
acc = np.trace(conf) / len(held_y)
print(f"int8 held-out accuracy {acc:.3f} over {len(held_y)} windows; input scale {in_scale}, zero {in_zero}; output {outd['quantization']}")
print("confusion (rows true: normal, outer race, inner race, rolling element):")
print(conf)
meta = {
    "window": W,
    "rate_hz": RATE,
    "domain_scale": SCALE,
    "domain_zero": ZERO,
    "input_scale": float(in_scale),
    "input_zero_point": int(in_zero),
    "output_scale": float(outd["quantization"][0]),
    "output_zero_point": int(outd["quantization"][1]),
    "held_out_accuracy": float(acc),
    "held_out_windows": int(len(held_y)),
}
json.dump(meta, open(os.path.splitext(out)[0] + ".json", "w"), indent=1)
# Sixty-four held-out windows and the int8 model's scores for them: the
# board's golden check.
pick = np.random.permutation(len(held_y))[:64]
np.stack([np.clip(np.round(held_q[i] / in_scale) + in_zero, -128, 127).astype(np.int8).reshape(-1) for i in pick]).tofile(os.path.splitext(out)[0] + "-golden-in.bin")
np.stack([scores[i].astype(np.int8) for i in pick]).tofile(os.path.splitext(out)[0] + "-golden-out.bin")
print("wrote", out, len(blob), "bytes, and the .json and golden files beside it")
