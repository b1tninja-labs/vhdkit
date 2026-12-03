# Crate layout

A single crate: `Cargo.toml`, `src/lib.rs`, `tests/`.

- Library code lives under `src/`; keep `lib.rs` to module declarations and re-exports. The crate is `no_std` with
  `alloc`; nothing in `src/` reads a file, a socket, a clock or a random source.
- One module per structure of [MS-VHDX]: `source` (the caller-supplied byte source), `error`, `guid`, `crc32c`,
  `header` (file type identifier and the two headers), `region`, `meta` (metadata table and the known items), `bat`,
  `parent` (the parent locator item and the chain), `log`, `disk` (the virtual-disk reader and its extents).
- Integration tests live in `tests/`, one file per module, and use only the public API. Unit tests sit beside the code
  in `#[cfg(test)]` modules. A row of `ROADMAP.md` that is not built has an `#[ignore]` stub in `tests/` whose reason
  names the row id; stubs are filled in, never deleted.
- Lints are configured in the manifest (`[lints]`), not with `#![...]` attributes scattered in files.

## Parallel work

Independent rows are built on separate branches, one worktree each, with disjoint files: a module in `src/` and its
file in `tests/`. A branch never edits `ROADMAP.md` or `docs/sources.md` (the integrator does, in the merge, from the
branch's report), `lib.rs` or another branch's module.
