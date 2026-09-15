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
