# Crate layout

The package is a single crate: `Cargo.toml`, `src/lib.rs`, `tests/`. The command-line front end is its binary target
`src/bin/vhdkit-cli/`, built only with the `cli` feature. One more package sits beside it, not a member of a workspace
(there is no `[workspace]` table): `vhdkit-allocprobe/` (the counting-allocator test crate, never published).

- Library code lives directly under `src/` (`tests/lint.rs` allows no directory there but `bin`); keep `lib.rs` to module declarations and re-exports. The crate is `no_std` with
  `alloc`; no library module reads a file, a socket, a clock or a random source.
- One module per structure of [MS-VHDX]: `source` (the caller-supplied byte source), `error`, `guid`, `crc32c`,
  `header` (file type identifier and the two headers), `region`, `meta` (metadata table and the known items), `bat`,
  `parent` (the parent locator item and the chain), `log`, `disk` (the virtual-disk reader and its extents). One module
  is not a structure of the format: `inspect`, the bounded inspection of one image. `write`, behind the `write`
  feature, creates new images (the `ByteStore` trait and the encoders); behind the same feature `session` is a writable
  open of an existing image (headers, log, replay into the file) and `logwrite` encodes log entries.
- Integration tests live in `tests/`, mostly one file per module, and use only the public API; the rest are cross-cutting
  (`read`, `diff`, `hostile`, `fuzz`, `model`, `real_images`, `windows_layout`, `windows_hostile`, `lint`). The CLI's tests (`cli`, `blocks_read`, `import_child`, `hostile_args`, `special_files`)
  run the binary and need the `cli` feature. Unit tests sit beside the code
  in `#[cfg(test)]` modules. A row of `ROADMAP.md` that is not built has an `#[ignore]` stub in `tests/` whose reason
  names the row id; stubs are filled in, never deleted.
- Lints are configured in the manifest (`[lints]`), not with `#![...]` attributes scattered in files.

## Parallel work

Independent rows are built on separate branches, one worktree each, with disjoint files: a module in `src/` and its
file in `tests/`. A branch never edits `ROADMAP.md` or `docs/sources.md` (the integrator does, in the merge, from the
branch's report), `lib.rs` or another branch's module.
