# Publishing vhdkit to crates.io

`vhdkit` and `vhdkit-cli` 0.1.0 were published on 2026-12-05, the first publish with an API token, by the
coordinating session, which also reported adding the Trusted Publisher entries. `vhdkit` and `vhdkit-cli` 0.1.1
were published on 2026-12-14 by `release.yml` on the tag `v0.1.1` through Trusted Publishing: crates.io records both
versions as published by GitHub Actions run 49228308518 on the commit `e596618` (read from the crates.io API on
2026-12-19), so the Trusted Publisher entries work. 0.2.0 of both followed on 2027-01-02, by `release.yml` run 53270170104 on the tag `v0.2.0` (commit `793f934`).
A release is a tag push. This page follows `rdpkit`'s `docs/publishing.md`.

Source for the Trusted Publishing facts: the crates.io page <https://crates.io/docs/trusted-publishing>, read
2026-12-05 by the coordinating session (RFC 3691 is the design). Re-read it before relying on a detail.

## What is published and what is not

| Package | Directory | Published? | Why |
|---|---|---|---|
| `vhdkit` | `.` | yes, first | the library; `no_std` with `alloc`, no dependencies |
| `vhdkit-cli` | `vhdkit-cli/` | yes, second | the command-line front end; depends on `vhdkit` (feature `write`) and `getrandom` |
| `vhdkit-allocprobe` | `vhdkit-allocprobe/` | never | a test-only crate holding the one `unsafe` impl (a counting allocator) |

`vhdkit-cli` and `vhdkit-allocprobe` are separate packages inside the library's directory, not members of a workspace
(there is no `[workspace]` table), so `cargo publish -p` does not apply: the workflow publishes the library from the
root and the front end with `--manifest-path vhdkit-cli/Cargo.toml`, after waiting for the index.

## Path dependencies (done 2026-12-05)

- `vhdkit-cli/Cargo.toml` depends on `vhdkit = { path = "..", version = "<the release>" }` (cargo drops `path` on
  publish and uses `version`); bump both together. The library has no dependencies.
- `vhdkit-allocprobe` is never published; its `vhdkit = { path = ".." }` dev-dependency stays.

Publish order: `vhdkit`, then `vhdkit-cli`.

## `cargo package` results (2026-12-05)

Checked first on 2026-12-05 for 0.1.0, and describing what 0.1.1 ships:

- `vhdkit`: the `include` allow-list in `Cargo.toml` means a new file never ships by accident. `cargo package` verifies
  it before a release. No disk image, capture, kernel or file from a real machine ships: the tests build their images
  in code, and `tests/real_images.rs` reads files named by environment variables. `docs/tiny_image.txt` must ship,
  because `src/disk.rs` includes it.
- `vhdkit-cli`: ships its sources, tests, `README.md`, `LICENSE`, `NOTICE` and tool configuration (0.1.0 shipped
  without the last two; 0.1.1 added them). `cargo package`
  cannot verify it until the matching `vhdkit` version is on crates.io, because it resolves the dependency there;
  check `cargo package --list` before the tag.

## One-time setup, in order

Done for 0.1.0, as reported by the publishing session, and exercised by the 0.1.1 release (`release.yml` has run once,
for `v0.1.1`):

1. On crates.io, for each of `vhdkit` and `vhdkit-cli`: Settings, Trusted Publishing: repository owner
   `b1tninja-labs`, repository `vhdkit`, workflow `release.yml`, environment `release`.
2. On GitHub: Settings, Environments: `release` exists, with required reviewers.

## The `write` requirement and `getrandom` (2027-01-01)

Since `import` and `child`, `vhdkit-cli` needs `vhdkit` with the feature `write`, which the published 0.1.1 does not
have. So the next release of `vhdkit-cli` needs a new `vhdkit` published first, and the requirement in
`vhdkit-cli/Cargo.toml` raised to that version. `release.yml` already publishes in that order and needs no change; its
tag check does not look at the requirement. Until then `cargo package --list` works (what the workflow runs before
publishing), while a full `cargo package` or `cargo publish` of the front end fails with "`vhdkit` does not have that
feature" (seen on 2027-01-01). `release.yml` does not run the library's `--features write` tests; `ci.yml` does.

`getrandom` 0.3 (MIT OR Apache-2.0, minimum Rust 1.63; with `cfg-if` and, on Unix, `libc`, both MIT OR Apache-2.0) was
added for the new GUIDs: `std` has no random generator and `unsafe` is forbidden in `vhdkit-cli`. The library still
has no dependencies.

## A release

Bump `version` in both `Cargo.toml` files to the same value, and the `vhdkit` requirement in
`vhdkit-cli/Cargo.toml` with it, refresh the three tracked `Cargo.lock` files, date the `CHANGELOG.md` section, commit, tag `v<version>` and push the tag. The workflow
checks the tag against both versions, runs part of the checks of `ci` (fmt, clippy, debug tests and, for the library,
docs, on Linux only; not Rust 1.85, Windows, the CLI release or `stable-tests` runs, the `no_std` build or
`vhdkit-allocprobe`, so check `ci` is green on the commit before tagging), waits for the `release` environment approval, gets a
30-minute token and publishes the library, waits for the index, then publishes the front end. A published version
cannot be deleted, only yanked.

## Pinned actions

The workflow pins `actions/checkout` v6, `rust-lang/crates-io-auth-action` v1.0.6 and `dtolnay/rust-toolchain` by
commit, as `rdpkit` does (looked up there on 2026-12-05; not re-verified here). `ci.yml` still uses floating tags.
