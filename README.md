# vhdkit

Read-only, sans-I/O reader for VHDX virtual disk images, built from the published [MS-VHDX] specification.

Status: early (milestone M1 in progress). Implemented: GUID, CRC-32C, the file type identifier, the two headers and the
choice of the current one, the BAT geometry equations and entry layout, and the File Parameters item.
Not built: region table, metadata table, log replay, the virtual-disk reader, differencing and legacy VHD. `ROADMAP.md`
holds the obligation matrix (each unbuilt row has an `#[ignore]` stub under `tests/`), `PLAN.md` the design,
`docs/sources.md` what was read and what is still unverified.
`publish = false`: the name `vhdkit` is free (`ROADMAP.md`, D1), but publishing is the owner's decision. The core does no I/O and is `no_std` with `alloc`:
the caller supplies bytes through the `ByteSource` trait.

## Develop

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test
    cargo doc --no-deps

Minimum supported Rust version: 1.85 (see `docs/msrv.md`).
