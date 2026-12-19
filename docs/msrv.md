# MSRV policy

The minimum supported Rust version is **1.85**, declared as `rust-version` in the manifest and mirrored
in `clippy.toml` (`msrv`). It is the first release that supports edition 2024.

- CI runs the tests on stable and a job on 1.85 so the claim is tested, not asserted.
- Raising the MSRV is a minor-version change at best, announced in the changelog, and never silent.
- `rust-toolchain.toml` pins the channel `stable` for development only; it does not set the MSRV.
- `vhdkit-cli` has one test that needs `File::lock`, which is not available on Rust 1.85 (compiling it there fails with E0658; Windows only: a
  read that fails after a successful open, `a_read_error_after_a_successful_open_is_io_exit_4`). It is behind
  the Cargo feature `stable-tests`, off by default so that `cargo +1.85 test --no-run` compiles on every host.
  On a newer toolchain run `cargo test --features stable-tests` from `vhdkit-cli`. The CLI forbids `unsafe`
  and has no dependency, so no other way to hold a lock exists.
