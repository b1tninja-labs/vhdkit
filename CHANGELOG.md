# Changelog

## 0.1.0 (unreleased)

First version: a read-only, sans-I/O reader for VHDX images (headers, region table, metadata, BAT, dynamic, fixed and
differencing images, the log replayed in memory, parent chains), with the `vhdkit-cli` `inspect` front end in a
separate package. Checked against real Windows-written images (`docs/sources.md`). Not published; `publish = false`.
