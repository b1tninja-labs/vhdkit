# CI proposal

A workflow already exists: `.github/workflows/ci.yml` (on push to `main` and on pull requests). This file does not add
one; it records what that workflow covers, what it leaves out, and a proposed change for the owner to accept or refuse.

## Adopted

The proposed jobs below are now in `.github/workflows/ci.yml`, and have run on GitHub since (the ubuntu CLI leg was
reported green on 2026-12-04, commit `21e5fc8`). The file has since grown: the `check` matrix also covers
`vhdkit-allocprobe`, and the CLI's tests also run as a release build (the panic and deadline seams exist only in debug
builds). The list as adopted (historical where it says `vhdkit-cli/`: that package is now the `cli`
feature of `vhdkit`, so the root leg runs its lints and tests with `--features cli`):

- `check`: matrix `os: [ubuntu-latest, windows-latest]` x `crate: [., vhdkit-cli, vhdkit-allocprobe]`, `fail-fast: false`, stable Rust
  with `rustfmt` and `clippy`, `working-directory` set per crate, all four gates (the doc step with
  `RUSTDOCFLAGS=-D warnings`). The library's fuzz and hostile tests stay in the normal `cargo test`; expect about
  15-30 s.
- The `ubuntu-latest` / `vhdkit-cli` leg had `continue-on-error: true` (as an expression on the matrix), because the
  CLI tests had never run on Linux. It was removed on 2026-12-04 (`21e5fc8`) once the leg was green, so every leg now
  blocks.
- `msrv`: Rust 1.85, `cargo test` in `.` and in `vhdkit-cli`, ubuntu only. It calls `cargo +1.85 test`, because each
  crate's `rust-toolchain.toml` says `stable` and would otherwise override the installed 1.85 (the old job had this
  defect and was in effect testing on stable).
- `nostd`: ubuntu only, stable Rust with the `x86_64-unknown-none` target added through the action's `targets:` input,
  `cargo build --lib --target x86_64-unknown-none` in `.`. That target ships no `std`, so the build proves the library's
  `no_std` + `alloc` claim. Built clean on 2026-12-03 on stable and on 1.85 (run locally; the CI job was added the same
  day).
- Action pins are unchanged: `actions/checkout@v4`, `dtolnay/rust-toolchain@stable` and `@1.85`.

The sections below describe the workflow as it was before this change.

## What exists

- Job `check`, on `ubuntu-latest` with stable Rust and `rustfmt`, `clippy`: `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`, and `cargo doc --no-deps` with `RUSTDOCFLAGS=-D warnings`.
- Job `msrv`, on `ubuntu-latest` with Rust 1.85: `cargo test` only.

All of it runs in the repository root, which is the `vhdkit` library crate.

## What it leaves out

1. **`vhdkit-cli` is not built or tested.** It has its own `Cargo.toml` and `Cargo.lock` and is not a workspace member,
   so nothing in the root jobs touches it. Its contract tests (`vhdkit-cli/tests/cli.rs`) never run in CI.
2. **Windows is not covered.** The CLI's share mode (`share_mode(7)`, `seek_read`) is behind `cfg(windows)` and is the
   path its tests have run on. The library is portable, but an `ubuntu-latest`-only matrix tests no Windows code at all.
3. **The MSRV job does not cover the CLI.** It runs `cargo test` in the library only. (Not running `fmt`, `clippy` or
   `doc` on 1.85 is reasonable, since lints differ by toolchain.)

## Proposed jobs

Gate commands, as in `AGENTS.md`, per crate directory:

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps

Matrix for the stable job: `os: [ubuntu-latest, windows-latest]` and `crate: [., vhdkit-cli]`, each step with
`working-directory: ${{ matrix.crate }}`. Keep the doc step for both crates. `rustfmt` and `clippy` as toolchain
components, as today.

MSRV job: Rust 1.85, `cargo test` in `.` and in `vhdkit-cli`. Do not raise `rust-version` without changing
`clippy.toml`, `docs/msrv.md` and the workflow together (`AGENTS.md`).

Optional: `cargo check --target x86_64-unknown-linux-gnu` is redundant once Linux runs the real tests.

## The CLI on Unix

`vhdkit-cli/src/input.rs` has a `cfg(unix)` branch: `read_some` calls `std::os::unix::fs::FileExt::read_at`, and the
`share_mode` call is inside `#[cfg(windows)]`, so no Unix code names a Windows API. Checked by reading, and by
`cargo check` and `cargo clippy --all-targets -- -D warnings` for `--target x86_64-unknown-linux-gnu` on the Windows
development machine (both clean). That proves the code type-checks and lints, not that it behaves. When this was
written the binary had not been run on Linux; the Linux leg of the matrix was the first real run, and it went green
(`21e5fc8`).

Doubts, not verified:

- `read_some` has one tail expression per `cfg`; on a target that is neither Windows nor Unix it would not compile.
  Acceptable for now, and it fails loudly.
- On Unix, `open` on a FIFO or a device node can block before the `is_file` check runs, since the check follows the
  open; the 60 second deadline thread would end it with an `io` error. A caller handing an untrusted path should treat
  that as a cost, or check the file type itself first.
- On both platforms a concurrent writer can change bytes between reads (Unix takes no lock; Windows share mode 7 allows
  it), so the output can describe a file in motion.
- The tests in `cli.rs` use `std::env::temp_dir()` and `CARGO_BIN_EXE_vhdkit-cli`, neither Windows specific; they were
  first run on Windows only and now run on Linux in CI.
