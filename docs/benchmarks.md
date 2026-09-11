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

| board | arch | kind | suite | measured | commit |
| --- | --- | --- | --- | --- | --- |
| `frdm-mcxn947` | mcxn | silicon | PASS 72/72 | 2026-09-11 | `a79caa3` |
| `qemu-virt-aarch64` | aarch64 | emulated | PASS 72/72 | 2026-09-11 | `a79caa3` |
| `qemu-virt-riscv64` | riscv64 | emulated | PASS 72/72 | 2026-09-11 | `a79caa3` |

## Time, in nanoseconds

The comparable figures: what a part takes in wall time, whatever it is clocked at.

| metric | mcxn | aarch64* | riscv64* |
| --- | ---: | ---: | ---: |
| `critical-section` | 4 879 | 872 | 1 122 |
| `ctx-switch` | 37 762 | 9 067 | 6 142 |
| `irq-latency-typical` | 6 366 | 4 000 | 4 943 |
| `irq-latency-worst` | 6 366 | 51 911 | 117 515 |
| `loaded-jitter` | 2 795 | 1 183 410 | 1 727 889 |

\* emulated: the host's figures, not a part's.

## The same, in core cycles

What the part spent rather than how fast it is clocked. A cycle count that moves
while the nanoseconds hold still is a clock change; the reverse is a code change.

| metric | mcxn | aarch64* | riscv64* |
| --- | ---: | ---: | ---: |
| `critical-section` | 735 | 63 | 1 366 |
| `ctx-switch` | 5 688 | 655 | 7 475 |
| `irq-latency-typical` | 959 | 289 | 6 015 |
| `irq-latency-worst` | 959 | 3 750 | 143 000 |
| `loaded-jitter` | 421 | 85 488 | 2 102 600 |

\* emulated: the host's figures, not a part's.

## Deviation, in parts per thousand

| metric | mcxn | aarch64* | riscv64* |
| --- | ---: | ---: | ---: |
| `tick-deviation` | 0 | 111 | 158 |

\* emulated: the host's figures, not a part's.

## Counts

| metric | mcxn | aarch64* | riscv64* |
| --- | ---: | ---: | ---: |
| `soak-iterations` | 5 543 | 52 369 | 32 704 |

\* emulated: the host's figures, not a part's.

