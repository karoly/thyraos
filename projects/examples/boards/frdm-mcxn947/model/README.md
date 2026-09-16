# The demo's model, as the board embeds it

Build inputs of the FRDM-MCXN947 board application (`../src/model.rs`
embeds them), committed so the image builds from a clean checkout.
About 72 KB in all.

| file | what it is |
| --- | --- |
| `program.bin` | the Neutron compiler's sequencer program for the model: `(u16 register, u16 zero, u32 value)` entries, 21 jobs, replayed by `thyra_drivers::mcxn::npu::run_program` |
| `weights.bin` | the compiled model's constants (weights, biases, scales), the `NeutronWeights` tensor, read by the block from flash |
| `golden-in.bin` | 64 held-out windows of 960 int8 samples, the model's input domain |
| `golden-out.bin` | the converter's int8 interpreter's four scores for each of them |
| `model.json` | the numbers the host needs: the window, the rate, the input domain's scale and zero point, the held-out accuracy |

The network is three strided 1-D convolutions, a global average and a
fully connected head over a 960-sample window at 5 kHz, four classes
(normal, outer race, inner race, rolling element); 91.4 % on the
held-out records when this was written. How it is trained, compiled
and split into these files is in `tools/neutron/README.md`; the plan
and the measurements are in `docs/plan-npu-demo.md`.

Trained on "Bearing database, Evaluation of isolated cases" (Zenodo
record 8241764, Universidad Politécnica de Madrid, CC-BY 4.0).

## As a file on the board

The same model can live on the board's root filesystem as `/model`
instead of in the image (the board loads the file when it exists and
falls back to the built-in model otherwise):

```sh
npu-demo model pack --dir projects/examples/boards/frdm-mcxn947/model \
  --out model.bin --scratch 2880      # the compiler's scratchSize
npu-demo model put --board 192.168.1.56 --file model.bin
npu-demo model remove --board 192.168.1.56
```

The file is a 32-byte header (`wire::model_file`), the program, the
weights. It must match the image's window (960), classes (4) and
buffer sizes (program up to 2624 bytes, weights up to 7424, scratch up
to 2880: the shipped model's sizes, since the debug image is at the
edge of its RAM); a file that does not is refused with a message and
the built-in model stays.
