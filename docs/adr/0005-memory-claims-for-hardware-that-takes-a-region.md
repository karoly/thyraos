# Memory claims, for hardware that takes a region

**Status:** accepted

## Context

Some hardware does not merely read a buffer it was handed. It takes a
span of memory over. The LPC55S69's manual says the PowerQUAD claims
the whole of SRAM4 once its vector engines are enabled: whatever the
linker put there is gone, and nothing in the build would have said so.
The same shape appears wherever a block has a private RAM aliased into
the address map, and a milder version wherever a controller owns
descriptor rings a board carved out by hand.

The tree already described those carve-outs. A `thyra,region` node
declares a span set aside for one purpose, and every linker script was
written to stay out of them. But that was a convention held together by
comments: nothing checked at build time and nothing checked at run
time, so two subsystems could be pointed at one span and the first
sign would be corruption.

Meanwhile the device registry had just learned ownership: who holds an
LED, who holds a block device, released when the holding thread dies.
Memory is the same question asked of a different resource.

## Decision

The kernel keeps a table of memory claims, `kernel::mem`. Anything that
takes memory it was not linked with says so there first, and a claim
that would overlap a live one is refused. The refusal carries the
holder, because "that region is busy" is not useful and "the
cross-core ring holds 0x0400_0000 for 32 KiB" is.

Three holders, differing only in how they end:

- **The image**, reserved once at boot from the two symbols its linker
  script defines, `__ram_start` and `__stack_top`. Every board's script
  gained the first; the kernel does the rest with no per-board code.
  This is what stops a block being pointed at the span the kernel's own
  stacks stand in.
- **A region the tree declared**, reserved at boot from a table the
  tree compiler generates for every `thyra,region` node. The convention
  the comments described is now checked.
- **A driver or a thread**, claiming at bring-up or through the API.
  A thread's claims are released when it exits or is killed, exactly
  as its devices are.

The distinction that matters, and the one this got wrong first: a
buffer a caller **lends** a block is not a takeover. It is an ordinary
static, exclusive by its own borrow, and it may sit in the image's RAM
like anything else. Only what the block **takes over** is claimed. So a
driver's enable call names both, and only the second is checked:

```rust
pq.engines(workspace, takes, "pq0")
```

where `takes` is empty on a part whose block aliases nothing, and
carries the bank on a part whose block aliases one.

`lsmem` lists the live claims under the memory map, so the question
"what is in this region" has an answer at the prompt.

## Consequences

- A driver that would take over occupied memory fails at its enable
  call, naming what it hit, instead of corrupting it.
- The board trees' region nodes are load-bearing rather than
  documentation, and a board that declares one gets the protection
  with no code.
- The table is small, fixed and searched linearly. A system with more
  than a handful of these has a different problem.
- Claims are spans, not permissions: nothing stops a wild pointer.
  This catches the deliberate act of enabling hardware over memory
  something else is using, which is the failure that has no other
  warning.
