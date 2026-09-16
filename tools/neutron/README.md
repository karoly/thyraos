# Running NXP's Neutron compiler here

The eIQ Neutron SDK is Linux x86-64 and is not redistributed in this
repository. Download it from NXP (eIQ Neutron SDK, this work used
3.2.3) and put it somewhere local; the steps below turn it into two
container images so the compiler runs on any host, including Apple
Silicon, through emulation. The purpose is to read what the compiler
emits (microcode, sequencer bytecode) and so learn the N1-16 register
interface, written up in
[docs/MCXN947/npu-register-recipe.md](../../docs/MCXN947/npu-register-recipe.md).

## Build the images

The SDK's top directory ships mode 700; make it traversable first, or
the container cannot read it:

```sh
SDK=~/Workspace/eiq-neutron-sdk-linux-3.2.3
chmod 755 "$SDK"
# The compiler image (x86-64, copies the SDK in so no host mount is needed):
docker build --platform linux/amd64 -f tools/neutron/Dockerfile.sdk -t neutron-sdk:3.2.3 "$SDK"
# The model generator (native arm64 TensorFlow, no emulation, no crash):
docker build --platform linux/arm64 -f tools/neutron/Dockerfile.tfgen -t tfgen:arm64 tools/neutron
```

The compiler binaries run under x86-64 emulation. TensorFlow does not:
it crashes under emulation, so the model generator is a native arm64
image and the two exchange files through a Docker named volume, which
is reliable where a host bind mount under colima is not.

## Convert a one-layer model and read the register recipe

```sh
docker volume create nwork
# 1. Generate the INT8 conv model into the shared volume (native arm64):
docker run --rm --platform linux/arm64 -v nwork:/work tfgen:arm64 \
  python3 /make_conv.py /work/conv1.tflite
# 2. Dump the sequencer bytecode: the (register, value) writes for the conv:
docker run --rm --platform linux/amd64 -v nwork:/work neutron-sdk:3.2.3 \
  neutron-compiler --input /work/conv1.tflite --target mcxn94x \
    --output /work/conv1_seq.tflite --use-sequencer --dump-bytecode
# The standard microcode (kernel calls) instead:
docker run --rm --platform linux/amd64 -v nwork:/work neutron-sdk:3.2.3 \
  neutron-compiler --input /work/conv1.tflite --target mcxn94x \
    --output /work/conv1_c.tflite --dump-microcode --dump-microcode-format sparse
```

`neutron-compiler --show-targets` lists the parts; `--dump-target
mcxn94x <file>` writes the target's hardware parameters.

## The NPU demo's model

`prepare_bearing.py` turns the bearing dataset (Zenodo record 8241764,
downloaded outside the tree as `.mat` files) into the demo's record
format, decimated to the streaming rate, and `train_vib.py` trains the
classifier on it and writes a fully int8 TFLite model plus the numbers
the board and the host need. The same container and volume as above,
with the records copied into the volume (host bind mounts under colima
are not reliable):

```sh
(cd ~/Workspace/datasets/bearing-citef-8241764 && tar -cf - *.mat) \
  | docker run -i --rm -v nwork:/work tfgen:arm64 \
      sh -c 'mkdir -p /work/citef && tar -C /work/citef -xf -'
C=$(docker create -v nwork:/work tfgen:arm64 true) \
  && docker cp tools/neutron/prepare_bearing.py $C:/work/ \
  && docker cp tools/neutron/train_vib.py $C:/work/ && docker rm $C
docker run --rm -v nwork:/work tfgen:arm64 \
  python3 /work/prepare_bearing.py /work/citef /work/bearing 5000
docker run --rm -v nwork:/work tfgen:arm64 \
  sh -c 'cd /work && python3 train_vib.py /work/bearing /work/bear.tflite 960'
# Compile for the sequencer with the register dump, and once in the
# standard mode to read scratchSize from the header:
docker run --rm --platform linux/amd64 -v nwork:/work neutron-sdk:3.2.3 \
  neutron-compiler --input /work/bear.tflite --target mcxn94x \
    --output /work/bear_seq.tflite --use-sequencer --dump-bytecode > bear_seq.log
```

The prepared records (`manifest.txt` and the float32 files) are also
what the host tool streams: copy `/work/bearing` out of the volume
with `docker cp`, and `npu-demo dataset --dir` prints what it holds.

The board replays the `Addr = NNN Data = 0x...` lines of the compile
log packed as `u16 register, u16 zero, u32 value`, and needs the
compiled model's `NeutronWeights` tensor (a constant input of the
custom operator in `bear_seq.tflite`, read with TensorFlow's flatbuffer
schema) and the 64 golden windows the trainer writes beside the model.
They go to `projects/examples/boards/frdm-mcxn947/model/` as
`program.bin`, `weights.bin`, `golden-in.bin` and `golden-out.bin`;
`demo model` at the board's shell runs the check
(`docs/plan-npu-demo.md`, phase 2).

The trainer takes a split as its fourth argument: `record` (the
manifest's held-out records) or `random` (a quarter of the windows,
which leaks records and is only a ceiling); then the epochs, and the
network, `base` or `wide`. It exports an average of the weights over
the last third of training, and prints the int8 model's confusion over
the held-out records.
