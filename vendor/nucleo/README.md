# nucleo, vendored

[nucleo](https://github.com/helix-editor/nucleo) 0.5.0 as published on
crates.io (upstream revision `a1d3053aa887dae0184073120c48bd51f6f73218`),
licensed under the MPL-2.0 in `LICENSE`. The workspace uses it through
`[patch.crates-io]`.

Upstream matches on a rayon pool built with no panic handler, so a panic
while matching aborts the whole process.

## Changes

- `Nucleo::tick` runs each matching job inside `catch_unwind`. After a
  panic the worker marks the job cancelled, so the next tick publishes
  nothing from it. The panic payload is dropped inside a second
  `catch_unwind`.
- `Nucleo::failed()` returns true once a job has panicked. From then on
  `tick` starts no job, and the snapshot keeps the last complete match.
- The `fault-injection` feature adds `Nucleo::fail_next_match()`, which
  makes the next job panic while it scores new items or after it rescores
  one. Only tests enable it. view-native's
  `a_failed_rescore_keeps_the_last_complete_match` tests the reset.
- `Cargo.toml` adds the `fault-injection` feature, names `nucleo-matcher` from
  crates.io in place of the upstream workspace path, drops the upstream
  `[workspace]` and allows `unused_parens`, which upstream's own source trips.
- The upstream README, changelog and CI files are left out.

`UPSTREAM.patch` holds the `src/` changes, the ones upstream could take. It
applies to the published 0.5.0 crate. The `Cargo.toml` changes above are local
to this tree.

The code under `vendor/` is upstream's, and view's lint, style and size
gates do not read it. The changes listed here are the only ones allowed,
so that a refresh against a new upstream release is the same short list
reapplied.
