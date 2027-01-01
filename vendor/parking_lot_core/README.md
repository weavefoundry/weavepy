# parking_lot_core (WeavePy's copy)

This is `parking_lot_core` 0.9.12 from crates.io, under the MIT or Apache-2.0
license (see `LICENSE-MIT` and `LICENSE-APACHE`). `parking_lot` picks it up
through `[patch.crates-io]` in the root `Cargo.toml`.

## What differs

One function is added, `start_over_in_child` in `src/parking_lot.rs`, and
`src/lib.rs` allows warnings, as cargo does for a crate from the registry.
Nothing else is changed.

Every lock of `parking_lot` shares one table of sleeping threads per process,
whose buckets have locks of their own. A process that forks while another
thread is going to sleep, or is being woken, leaves its child a bucket that
nobody will ever unlock, and the child hangs at the next lock that falls in
it. Threads that slept at the time stay queued as well, though their memory
soon belongs to other threads. The table is private to the crate, so only the
crate can replace it. WeavePy calls the function first thing in the child of
`os.fork()`, whose programs go on to run Python code.

## Updating

Copy the new version's `src`, `build.rs`, `Cargo.toml.orig` (as `Cargo.toml`),
and licenses over these, and make the two changes again.
