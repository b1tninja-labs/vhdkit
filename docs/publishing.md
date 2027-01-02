# Publishing vhdkit to crates.io

`vhdkit` and `vhdkit-cli` 0.1.0 were published on 2026-12-05, the first publish with an API token, by the
coordinating session, which also reported adding the Trusted Publisher entries. `vhdkit` and `vhdkit-cli` 0.1.1
were published on 2026-12-14 by `release.yml` on the tag `v0.1.1` through Trusted Publishing: crates.io records both
versions as published by GitHub Actions run 49228308518 on the commit `e596618` (read from the crates.io API on
2026-12-19), so the Trusted Publisher entries work. 0.2.0 of both followed on 2027-01-02, by `release.yml` run 53270170104 on the tag `v0.2.0` (commit `793f934`).
Those `vhdkit-cli` releases are the last of
that package: since the CLI became the `cli` feature of `vhdkit`, only `vhdkit` is released. 0.1.0, 0.1.1 and 0.2.0 of
`vhdkit-cli` stay on crates.io.
A release is a tag push. This page follows `rdpkit`'s `docs/publishing.md`.

Source for the Trusted Publishing facts: the crates.io page <https://crates.io/docs/trusted-publishing>, read
2026-12-05 by the coordinating session (RFC 3691 is the design). Re-read it before relying on a detail.

## What is published and what is not

| Package | Directory | Published? | Why |
|---|---|---|---|
| `vhdkit` | `.` | yes | the library (`no_std` with `alloc`, no dependencies by default) and, behind `cli`, the `vhdkit-cli` binary |
| `vhdkit-cli` | none (removed) | no further releases | 0.1.0, 0.1.1 and 0.2.0 remain; the binary is now `cargo install vhdkit --features cli` |
| `vhdkit-allocprobe` | `vhdkit-allocprobe/` | never | a test-only crate holding the one `unsafe` impl (a counting allocator) |

`vhdkit-allocprobe` is a separate package inside the library's directory, not a member of a workspace (there is no
`[workspace]` table).

## Path dependencies (done 2026-12-05)

Historical for the CLI: the former `vhdkit-cli` package depended on `vhdkit` by path and version, and was published
after it. Today:

- `vhdkit-allocprobe` is never published; its `vhdkit = { path = ".." }` dev-dependency stays.
- There is no publish order: one package.

## `cargo package` results (2026-12-05)

Checked first on 2026-12-05 for 0.1.0, and describing what 0.1.1 ships:

- `vhdkit`: the `include` allow-list in `Cargo.toml` means a new file never ships by accident. `cargo package` verifies
  it before a release. No disk image, capture, kernel or file from a real machine ships: the tests build their images
  in code, and `tests/real_images.rs` reads files named by environment variables. `docs/tiny_image.txt` must ship,
  because `src/disk.rs` includes it.
- The CLI's sources (`src/bin/`), tests and `docs/cli.md` ship in `vhdkit`. A default `cargo package` or `cargo publish`
  verifies the library only; `cargo package --features cli` verifies the binary too.
- Historical: the former `vhdkit-cli` package shipped its own sources, tests, `README.md`, `LICENSE`, `NOTICE` and tool
  configuration (0.1.0 without the last two).

## One-time setup, in order

Done for 0.1.0, as reported by the publishing session, and exercised by the 0.1.1 release (`release.yml` has run once,
for `v0.1.1`):

1. On crates.io, for each of `vhdkit` and `vhdkit-cli` (the latter is no longer used by the workflow): Settings, Trusted Publishing: repository owner
   `b1tninja-labs`, repository `vhdkit`, workflow `release.yml`, environment `release`.
2. On GitHub: Settings, Environments: `release` exists, with required reviewers.

## The `write` requirement and `getrandom` (2027-01-01)

Historical: `import` and `child` made the separate front end need `vhdkit`'s `write` feature, which the published 0.1.1
did not have. The `cli` feature now enables `write` itself, so there is no requirement to raise.

`getrandom` 0.3 (MIT OR Apache-2.0, minimum Rust 1.63; with `cfg-if` and, on Unix, `libc`, both MIT OR Apache-2.0) was
added for the new GUIDs: `std` has no random generator and `unsafe` is forbidden. It is optional and only the `cli`
feature pulls it in; the default library has no dependencies.

## A release

0.2.0 is published, so the next release needs a new `version` above it (`cli` is an addition, so 0.2.1 is allowed by
Cargo's rules; the owner chooses). Until that release, `cargo install vhdkit --features cli` does not work from
crates.io.

Bump `version` in `Cargo.toml`, refresh the two tracked `Cargo.lock` files, date the `CHANGELOG.md` section, commit, tag
`v<version>` and push the tag. The workflow checks the tag against the version, runs part of the checks of `ci` (fmt,
clippy, debug tests and docs, with and without `cli`, on Linux only; not Rust 1.85, Windows, `--release` or
`stable-tests` runs, the `no_std` build or `vhdkit-allocprobe`, so check `ci` is green on the commit before tagging),
waits for the `release` environment approval, gets a 30-minute token and publishes `vhdkit`. A published version cannot
be deleted, only yanked.

## Pinned actions

The workflow pins `actions/checkout` v6, `rust-lang/crates-io-auth-action` v1.0.6 and `dtolnay/rust-toolchain` by
commit, as `rdpkit` does (looked up there on 2026-12-05; not re-verified here). `ci.yml` still uses floating tags.
