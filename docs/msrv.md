# MSRV policy

The minimum supported Rust version is **1.85**, declared as `rust-version` in the manifest and mirrored
in `clippy.toml` (`msrv`); `vhdkit-cli` and `vhdkit-allocprobe` declare the same and carry the same `clippy.toml`. It is the first release that supports edition 2024.

- CI runs the tests on stable and a job on 1.85 (`cargo +1.85 test`, for the library and for `vhdkit-cli`, not for
  `vhdkit-allocprobe`) so the claim is tested, not asserted. The library also builds for `x86_64-unknown-none`, which has
  no `std`.
- Raising the MSRV is a minor-version change at best, announced in the changelog, and never silent.
- `rust-toolchain.toml` pins the channel `stable` for development only; it does not set the MSRV.
