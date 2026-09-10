# One machine identity: the kernel holds the policy, the part supplies the fact

**Status:** accepted

## Context

The Ethernet bring-up needed a MAC address, and each family invented
one where it happened to be standing. The STM32H7's driver hashed the
die serial at 0x1FF1_E800, which is a good answer. The XMC4700's
returned a constant, because that part publishes no die serial. The
MCXN947's returned a different constant, with a comment admitting that
two of those boards on one segment would collide and that the flash
soldered next to the part carries a serial nobody had gone to fetch.

Three drivers, three policies, all of them expressed as "what MAC
address should this be", when the actual question underneath is "which
board is this". That question has other askers: a hostname, a serial in
a listing, a key derived per device. Answering it once, in the place
that is neither a family driver nor the network stack, is the fix.

The second problem was silence about quality. A constant is a
legitimate answer for a board with nothing to read, and it is also a
trap: it survives reboots, so it looks stable, and it is identical on
every board of the type, so a second one on the segment breaks the
first. A caller handed six bytes cannot tell the two apart, and the
board where it matters is the board where nobody is looking.

## Decision

The kernel keeps the identity, in `kernel::machine`. An image registers
a source at boot; a source fills a buffer and says how far it can be
trusted. Everything that wants an identity, or a MAC derived from one,
asks the kernel.

Three levels of trust, because there are three genuinely different
situations and collapsing them loses the thing worth knowing:

- **Board.** Read out of this part or something soldered to it. Stable
  across resets and different on the next board. The STM32H7's die
  serial and the FRDM-MCXN947's flash serial are these.
- **Model.** A constant compiled into the image, for a part with
  nothing to read. Stable across resets, and the same on every board of
  the type, so two of them collide. The XMC4700 Relax Kit lands here
  when its NOR does not answer the serial command.
- **Invented.** Stirred from this boot's timing, when nothing else
  exists. It differs after a reset, and two identical boards may well
  agree, which is exactly what a MAC address must not do. It is the
  automatic fallback so a board with no source still comes up and is
  diagnosable, and it reports itself as what it is.

The MAC address is derived rather than stored: bits for locally
administered and unicast, a byte of project marker, then four bytes of
an FNV-1a hash of the identity. Hashing rather than truncating matters
because a flash serial's differing bits are not evenly spread, and four
bytes off the end of one could be four bytes two boards share.

A board may register over the chip's source. The chip image registers
what the silicon offers, the board's `devices::register` runs
afterwards, and the last one wins. That is how the FRDM-MCXN947 gets a
real identity out of a part that has none: the chip registers nothing,
and the board registers the Winbond serial its FlexSPI can read.

Sources are called lazily, the first time anything asks, not at
registration. The MCXN's needs the QSPI controller up, which is not
true at boot and is by the time a network comes up.

## Consequences

`machine` in the shell prints the board, the identity bytes, the trust
level in words, and the address that comes out, and says plainly when
two of these boards would answer alike. `cat /dev/eth0` prints where
its MAC came from rather than only what it is.

The MCXN947's address changed from the fixed one, so its DHCP lease
changed with it. That was the point.

Boards with no registered source now get an invented address instead of
a fixed one. None of them run Ethernet today. When one does, it wants a
source, and the shell says so without being asked.
