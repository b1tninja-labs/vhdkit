# Changelog

## Unreleased

- The command-line front end is now the `cli` feature of `vhdkit` (`cargo install vhdkit --features cli`); the installed
  command is still `vhdkit-cli`. The feature turns on `write` and the optional `getrandom`; the default library is
  unchanged, with no dependencies. The separate package `vhdkit-cli` (0.1.0, 0.1.1, 0.2.0) stays on crates.io and gets
  no further releases.

## 0.2.0 (2027-01-01)

- `vhdkit`: new off-by-default `write` feature (`vhdkit::write`, `vhdkit::ByteStore`): create an empty dynamic or
  fixed image, import a raw disk, and create an empty differencing child of a parent. `write::Session` opens an
  existing image writably: it updates the headers, applies a pending log to the file, and can replace a child's parent
  locator paths through the log. `Session::write_at` writes whole logical sectors into a fixed, dynamic or differencing
  image, appending blocks and setting sector bitmap bits; writes are durable after `flush` or `close`. Windows has read
  back one imported dynamic image and an empty child of it; it also read a written child, fixed image and 4096-byte-sector
  image and replayed one pending log. Other shapes are checked with this crate's reader only. Without the feature the API does not change.
- `vhdkit-cli`: new `import` (a raw disk file into a new VHDX) and `child` (an empty differencing child of a parent)
  commands. The output is published only when complete and never over an input or an existing VHDX file. The CLI now
  needs the library's `write` feature and depends on `getrandom` for the new GUIDs.
- `vhdkit`: a parent locator string outside its item is reported with the same `Error::Invalid` text on 32-bit and
  64-bit targets.
- `vhdkit-cli`: `inspect`, `blocks` and `read` refuse a standard output or standard error redirected onto an input
  image (`>>`, `1<>`), including an opened parent, or one that cannot be opened for reading; before, JSON or error lines were appended to
  the image.
- `vhdkit-cli`: a value option rejects a value that starts with `--`, and an `--output` that names a directory is a
  usage error.
- `vhdkit-cli`: `inspect`, and `read --output FILE`, exit 4, not 0, when the success line cannot be written (`read` has
  already published the output file by then).

## 0.1.1 (2026-12-14)

Published to crates.io for `vhdkit` and `vhdkit-cli` through the release workflow (tag `v0.1.1`).

- `header::read_current` (and so every open) returns `Error::Source` or `Error::Limit` for a header slot the source
  cannot deliver, instead of using the other slot, which may be stale.
- A read refuses a payload or sector bitmap block that lies over a region or the log; `validate_bat` now counts unknown
  optional regions too.
- A non-zero `LogGuid` with a zero `LogLength` is `Error::Corrupt`, no longer treated as "no log".
- The log scan is linear in the log; an invalid run of entries was walked again from every entry in it.
- `vhdkit-cli`: new `blocks` (allocation map) and `read` (extract virtual disk bytes) commands.
- `vhdkit-cli`: on Windows `inspect` refuses a pipe or device path before opening it (0.1.0 connected to a pipe
  server first, which could then impersonate the caller), and JSON escapes control, bidirectional and invisible
  characters.

## 0.1.0 (2026-12-05)

First version: a read-only, sans-I/O reader for VHDX images (headers, region table, metadata, BAT, dynamic, fixed and
differencing images, the log replayed in memory, parent chains), with the `vhdkit-cli` `inspect` front end in a
separate package. Checked against real Windows-written images (`docs/sources.md`).
