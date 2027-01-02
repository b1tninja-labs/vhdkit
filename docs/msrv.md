# MSRV policy

The minimum supported Rust version is **1.85**, declared as `rust-version` in the manifest and mirrored
in `clippy.toml` (`msrv`); `vhdkit-allocprobe` declares the same and carries the same `clippy.toml`. It is the first release that supports edition 2024.

- CI runs the tests on stable and a job on 1.85 (`cargo +1.85 test`, for the library and, with `--features cli`, for the
  command-line binary; not for `vhdkit-allocprobe`) so the claim is tested, not asserted. The library also builds for `x86_64-unknown-none`, which has
  no `std`.
- Raising the MSRV is a minor-version change at best, announced in the changelog, and never silent.
- `rust-toolchain.toml` pins the channel `stable` for development only; it does not set the MSRV.
- The CLI's tests include one that needs `File::lock`, which is not available on Rust 1.85 (compiling it there fails with E0658; Windows only: a
  read that fails after a successful open, `a_read_error_after_a_successful_open_is_io_exit_4`). It is behind
  the Cargo feature `stable-tests`, off by default so that `cargo +1.85 test --features cli --no-run` compiles on every host.
  On a newer toolchain run `cargo test --features cli,stable-tests`. The CLI forbids `unsafe`
  and has no dependency that locks, so no other way to hold a lock exists.
