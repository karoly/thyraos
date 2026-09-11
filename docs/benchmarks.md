# Benchmarks

What each board actually does, measured by the validation suite and written
here by `cargo xtask report`. Nothing in this file is hand-edited.

These are measurements, not the bounds the suite tests against. A bound is set
at roughly three times the worst figure ever observed on that part, so it can
only catch a collapse; these numbers are what catch a regression. The suite
prints both, and `docs/testing.md` explains the tests themselves.

A board appears once it has been measured, and its row keeps the date and the
commit it was measured at. Boards are not all on the bench at once, so a figure
may predate the one beside it; the columns say when.

**An emulated column measures the host, not a part.** QEMU is in the tables
because the suite runs there and a regression shows up there first, but its
jitter and tick figures are a laptop's scheduler and its cycle counts are not a
part's. Marked with an asterisk, and never to be compared against silicon.

| board | arch | kind | profile | suite | measured | commit |
| --- | --- | --- | --- | --- | --- | --- |
| `frdm-mcxn947` | mcxn | silicon | release | PASS 72/72 | 2026-09-11 | `fbcc498` |
| `frdm-mcxn947` | mcxn | silicon | debug | PASS 72/72 | 2026-09-11 | `fbcc498` |
| `qemu-virt-aarch64` | aarch64 | emulated | release | PASS 72/72 | 2026-09-11 | `fbcc498` |
| `qemu-virt-aarch64` | aarch64 | emulated | debug | PASS 72/72 | 2026-09-11 | `fbcc498` |
| `qemu-virt-riscv64` | riscv64 | emulated | release | PASS 72/72 | 2026-09-11 | `fbcc498` |
| `qemu-virt-riscv64` | riscv64 | emulated | debug | PASS 72/72 | 2026-09-11 | `fbcc498` |

## Time, in nanoseconds

The comparable figures: what a part takes in wall time, whatever it is clocked at.

| metric | mcxn rel | mcxn dbg | aarch64 rel* | aarch64 dbg* | riscv64 rel* | riscv64 dbg* |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `critical-section` | 663 | 4 880 | 263 | 908 | 171 | 802 |
| `ctx-switch` | 6 905 | 37 765 | 3 077 | 9 522 | 803 | 4 815 |
| `irq-latency-typical` | 637 | 6 367 | 2 564 | 3 719 | 2 305 | 5 226 |
| `irq-latency-worst` | 637 | 6 367 | 16 440 | 39 319 | 61 499 | 169 704 |
| `loaded-jitter` | 1 135 | 2 821 | 1 457 735 | 1 265 592 | 1 713 133 | 1 787 281 |

\* emulated: the host's figures, not a part's.

## The same, in core cycles

What the part spent rather than how fast it is clocked. A cycle count that moves
while the nanoseconds hold still is a clock change; the reverse is a code change.

| metric | mcxn rel | mcxn dbg | aarch64 rel* | aarch64 dbg* | riscv64 rel* | riscv64 dbg* |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `critical-section` | 100 | 735 | 20 | 65 | 209 | 984 |
| `ctx-switch` | 1 040 | 5 688 | 234 | 681 | 980 | 5 902 |
| `irq-latency-typical` | 96 | 959 | 195 | 266 | 2 812 | 6 406 |
| `irq-latency-worst` | 96 | 959 | 1 250 | 2 812 | 75 000 | 208 000 |
| `loaded-jitter` | 171 | 425 | 110 837 | 90 512 | 2 089 200 | 2 190 600 |

\* emulated: the host's figures, not a part's.

## Deviation, in parts per thousand

| metric | mcxn rel | mcxn dbg | aarch64 rel* | aarch64 dbg* | riscv64 rel* | riscv64 dbg* |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `tick-deviation` | 0 | 0 | 127 | 144 | 132 | 165 |

\* emulated: the host's figures, not a part's.

## Counts

| metric | mcxn rel | mcxn dbg | aarch64 rel* | aarch64 dbg* | riscv64 rel* | riscv64 dbg* |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `soak-iterations` | 36 479 | 5 543 | 271 264 | 49 190 | 546 680 | 41 629 |

\* emulated: the host's figures, not a part's.

