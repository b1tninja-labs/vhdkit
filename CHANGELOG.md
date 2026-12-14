# Changelog

## Unreleased

- `header::read_current` (and so every open) returns `Error::Source` or `Error::Limit` for a header slot the source
  cannot deliver, instead of using the other slot, which may be stale.
- A read refuses a payload or sector bitmap block that lies over a region or the log; `validate_bat` now counts unknown
  optional regions too.
- A non-zero `LogGuid` with a zero `LogLength` is `Error::Corrupt`, no longer treated as "no log".
- The log scan is linear in the log; an invalid run of entries was walked again from every entry in it.

## 0.1.0 (unreleased)

First version: a read-only, sans-I/O reader for VHDX images (headers, region table, metadata, BAT, dynamic, fixed and
differencing images, the log replayed in memory, parent chains), with the `vhdkit-cli` `inspect` front end in a
separate package. Checked against real Windows-written images (`docs/sources.md`). Not published; `publish = false`.
