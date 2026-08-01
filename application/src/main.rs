//! Your application starts here. Run it: `cargo xtask run <target>`

#![no_std]

use thyra_kernel::prelude::*;

// Without `on = …` every core runs its own copy (AMP semantics);
// pin to core 0 for exactly one greeting.
#[task(prio = 2, stack = 4096, on = core(0))]
fn main() {
    kprintln!("Hello, world!");
}

thyra_kernel::app!();
