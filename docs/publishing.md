# Publishing vhdkit to crates.io

Nothing here has been run. No crate is published, `publish = false` is still set in both `Cargo.toml` files, and the
decision to publish is the owner's (ROADMAP D1). This page prepares the setup so that a release is a tag push. It
follows `rdpkit`'s `docs/publishing.md`.

Source for the Trusted Publishing facts: the crates.io page <https://crates.io/docs/trusted-publishing>, read
2026-12-05 by the coordinating session (RFC 3691 is the design). Re-read it before relying on a detail.

## What is published and what is not

| Package | Directory | Published? | Why |
|---|---|---|---|
| `vhdkit` | `.` | yes, first | the library; `no_std` with `alloc`, no dependencies |
| `vhdkit-cli` | `vhdkit-cli/` | yes, second | the `inspect` front end; depends on `vhdkit` by path |
| `vhdkit-allocprobe` | `vhdkit-allocprobe/` | never | a test-only crate holding the one `unsafe` impl (a counting allocator) |

`vhdkit-cli` and `vhdkit-allocprobe` are separate packages inside the library's directory, not members of a workspace
(there is no `[workspace]` table), so `cargo publish -p` does not apply: the workflow publishes the library from the
root and the front end with `--manifest-path vhdkit-cli/Cargo.toml`, after waiting for the index.

## Path dependencies to change before the first publish (not changed yet)

- `vhdkit-cli/Cargo.toml`: `vhdkit = { path = ".." }` must become `vhdkit = { path = "..", version = "0.1.0" }`
  (cargo drops `path` on publish and uses `version`). The library has no dependencies, so it has none to change.
- `vhdkit-allocprobe` is never published; its `vhdkit = { path = ".." }` dev-dependency stays.

Publish order: `vhdkit`, then `vhdkit-cli`.

## What `cargo package --list` ships (checked 2026-12-05)

Library: `.cargo_vcs_info.json`, `Cargo.toml`, `Cargo.toml.orig`, `Cargo.lock`, `LICENSE`, `NOTICE`, `README.md`,
`PLAN.md`, `ROADMAP.md`, `clippy.toml`, `rust-toolchain.toml`, `rustfmt.toml`, `.gitignore`, `.github/workflows/ci.yml`,
`docs/layout.md`, `docs/msrv.md`, `docs/sources.md`, `docs/tiny_image.txt` (included by `src/disk.rs`, so it must
ship), `src/*.rs` and `tests/*.rs`. `exclude` in `Cargo.toml` keeps `AGENTS.md`, `docs/ci-proposal.md` and
`docs/owner-decisions.md` out. No disk image, capture, kernel or file from a real machine ships: the tests build their
images in code (`tests/common/mod.rs`), and `tests/real_images.rs` reads files named by environment variables, which
are not stored in the repository. `docs/sources.md` holds notes derived from [MS-VHDX] and from reading real images
(layouts and field names, no extracted specification text beyond short field names); read it once more before the
first publish.

CLI: `Cargo.toml`, `README.md`, `src/main.rs`, `tests/cli.rs`, `tests/special_files.rs` and the tool configuration.

`cargo publish --dry-run` was not run: it refuses a crate with `publish = false`, and a real publish is the owner's act.

## One-time setup, in order

1. Check the names are still free: `https://crates.io/api/v1/crates/vhdkit` and `.../vhdkit-cli` answer 404 when free
   (both were free on 2026-12-03 for `vhdkit`; `vhdkit-cli` was not separately checked, check it).
2. Remove `publish = false` from the two published packages only when the owner says to publish.
3. The owner publishes `vhdkit` 0.1.0, then `vhdkit-cli` 0.1.0, once each with an API token (`cargo login`, then
   `cargo publish`); the token never enters the repository or an agent session.
4. On crates.io, for each of the two crates: Settings, Trusted Publishing, Add, GitHub: repository owner
   `b1tninja-labs`, repository name `vhdkit` (both crates, one repository), workflow filename `release.yml`,
   environment `release`.
5. On GitHub: Settings, Environments, New environment `release`, with required reviewers.
6. Revoke the first API token once Trusted Publishing works.

## A release

Bump `version` in both `Cargo.toml` files to the same value, commit, tag `v<version>` and push the tag. The workflow
checks the tag against both versions, runs the checks of `ci`, waits for the `release` environment approval, gets a
30-minute token and publishes the library, waits for the index, then publishes the front end. A published version
cannot be deleted, only yanked.

## Pinned actions

The workflow pins `actions/checkout` v6, `rust-lang/crates-io-auth-action` v1.0.6 and `dtolnay/rust-toolchain` by
commit, as `rdpkit` does (looked up there on 2026-12-05; not re-verified here). `ci.yml` still uses floating tags.
