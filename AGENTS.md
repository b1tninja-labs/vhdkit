# Instructions for coding agents

`vhdkit` is a Rust library crate (edition 2024, MSRV 1.85): a read-only, sans-I/O reader for VHDX virtual disk images,
built from [MS-VHDX]. `PLAN.md` is the design and the ladder, `ROADMAP.md` the obligation matrix and the open owner
decisions, `docs/sources.md` the specification spine and what is still unverified. This file takes precedence over
`D:\code\AGENTS.md` for work in this project. Read `docs/layout.md` before adding modules. It is not registered in
`PORTFOLIO.md` or `projecthub`; the coordinator does that.

The directory was plan-only on 2026-12-02. On 2026-12-03 the owner asked for the project to be created (scaffold,
research, ROADMAP), which overrides the earlier "plan only, no scaffold" rule, exactly as it did for `rdpkit` the day
before. The crate is a no-I/O core, `no_std` with `alloc`; the caller supplies bytes through `ByteSource`.

Published on crates.io: `vhdkit` 0.1.0 (2026-12-05), 0.1.1 (2026-12-14) and 0.2.0 (2027-01-02); `vhdkit-allocprobe` is
never published (`docs/publishing.md`). The command `vhdkit-cli` is a binary of this package behind the `cli` feature
(sources in `src/bin/vhdkit-cli/`, contract in `docs/cli.md`); the separate package of that name (0.1.0, 0.1.1, 0.2.0) gets
no further releases. It has five commands, `inspect`, `blocks`, `read`, `import` and `child`.

## Commands

Run from this directory, never from `D:\code`:

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test
    cargo clippy --all-targets --all-features -- -D warnings
    cargo test --features write
    cargo test --features cli
    cargo test --features cli,stable-tests    # not on Rust 1.85
    cargo doc --no-deps --all-features        # with RUSTDOCFLAGS=-D warnings

`python -m projecthub shells verify --rust D:/code/vhdkit` runs the gate set in one pass. CI also builds on Rust 1.85.
Do not raise `rust-version` without updating `clippy.toml`, `docs/msrv.md` and CI together. Add no dependency without
reading its licence and saying why; the default library has none, and the `cli` feature adds only `getrandom`
(`docs/publishing.md`).

## Invariants

1. **No layout, field value or section number from memory.** [MS-VHDX] lives in
   `D:\reference\msos\extracted\ms-vhdx.json`, not in the `openspecs` sqlite; cite the section in `docs/sources.md` in
   the same change as the row that uses it. The extraction lost every figure and equation; they were recovered on
   2026-12-03 from `[MS-VHDX].pdf` inside `D:\reference\msos\zips\windows.zip` (`docs/sources.md`, "M0 recovery": the
   figure rows from `pdftotext -raw`, the equations and the layout pictures from the PDF's raster images). Anything
   still unconfirmed is marked unverified there. The GUID byte order (R7) is no longer one of them: it was confirmed
   on real images on 2026-12-03 (`docs/sources.md`, "Real-image check").
7. **The name was checked on 2026-12-03 and is free** (`ROADMAP.md`, D1): 404 on the crates.io, PyPI and npm
   registries and no GitHub repository of that name. Publishing is a separate owner decision, so `publish = false`
   stays until the owner decides to publish.
2. **The legacy VHD specification is not in the corpus.** Write no `vhd.*` row's detail from memory; it is blocked on
   the document being supplied and read.
3. **The reader is read-only.** It never writes an image, never rewrites a header or a parent path, and replays the log
   only in memory, on request. Writing exists only behind the `write` feature (owner's go on 2027-01-01, `ROADMAP.md`
   D10), follows `docs/writer-plan.md`, and goes only through the caller's `ByteStore`; parents are never written, and
   the core still does no I/O. Without the feature nothing in the crate can write.
4. **Check before allocating.** No length, count or offset from the file sizes an allocation or a loop before it is
   checked against the file and a cap (`PLAN.md`, hostile-input stance).
5. **The matrix and the code agree.** `ROADMAP.md` rows are `Status | Obligation | Anchor | Test` (the Rust grammar
   `projecthub sync` reads); a row is `[ok]` only when the tests it names exist and would fail if the behaviour
   regressed (break the code once, watch it fail, revert). Tests for unbuilt rows are `#[ignore]` stubs under `tests/`
   whose reason names the row id; fill them in, never delete them.
6. **No third-party VHD or VHDX implementation is wrapped or copied from.** Reading one to find a bug in our reading of
   the specification is allowed; the specification stays the source of truth.

## Rules

- Never run a formatter, linter or cache cleaner from `D:\code`; never `cargo fmt` or `cargo clippy --fix` outside this
  directory.
- `unsafe` is forbidden by the manifest's lint table; `tests/lint.rs` also greps `src/` for I/O, clock and randomness.
- Write scratch output outside the repository (`C:\scratch-r22` or the temp directory); `git add -A` will commit it.
- Do not delete a markdown heading; the pre-commit hook refuses it.
- Commit messages carry no AI attribution trailer.
