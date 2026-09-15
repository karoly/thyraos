# Build a tiny deterministic INT8 CONV_2D TFLite model to feed the
# Neutron compiler: 5x5x1 input, one 3x3 filter, stride 1, VALID
# padding, full integer quantization. Built from a raw tf.nn.conv2d
# concrete function (not Keras), because TF 2.16's Keras 3 breaks the
# TFLite converter. Run inside the tfgen image, writing into the shared
# volume: python3 make_conv.py /work/conv1.tflite
import sys, numpy as np, tensorflow as tf
out = sys.argv[1] if len(sys.argv) > 1 else "/work/conv1.tflite"
np.random.seed(1)
W = tf.constant(np.arange(9, dtype=np.float32).reshape(3, 3, 1, 1) / 9.0 - 0.5)
B = tf.constant([0.1], tf.float32)

@tf.function(input_signature=[tf.TensorSpec([1, 5, 5, 1], tf.float32)])
def f(x):
    return tf.nn.bias_add(tf.nn.conv2d(x, W, strides=[1, 1, 1, 1], padding="VALID"), B)

def rep():
    for _ in range(64):
        yield [np.random.rand(1, 5, 5, 1).astype(np.float32)]

c = tf.lite.TFLiteConverter.from_concrete_functions([f.get_concrete_function()])
c.optimizations = [tf.lite.Optimize.DEFAULT]
c.representative_dataset = rep
c.target_spec.supported_ops = [tf.lite.OpsSet.TFLITE_BUILTINS_INT8]
c.inference_input_type = tf.int8
c.inference_output_type = tf.int8
open(out, "wb").write(c.convert())
print("wrote", out, len(open(out, "rb").read()), "bytes")
