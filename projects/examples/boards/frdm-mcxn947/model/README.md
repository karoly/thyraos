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
