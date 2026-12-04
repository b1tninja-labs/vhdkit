# vhdkit-cli

A child-process front end of `vhdkit::inspect` for a caller that must not load an image parser in its own process (a
privileged broker looking at an untrusted file). It makes one bounded, read-only inspection of one VHDX file and prints
one line of JSON. It is a separate crate so the `vhdkit` library keeps `unsafe` forbidden and no I/O. `publish = false`,
as for the library.

## Contract

    vhdkit-cli inspect [--max-bytes N] [--max-entries N] <path>

- `--max-bytes N`: the most bytes read from the file in total (default 8 MiB). More is a `limit` error.
- `--max-entries N`: the most payload block entries scanned to classify the disk type (default 4096). The scan stopping
  early gives `"disk_type":"undetermined"`, not an error.
- Each option may appear once and takes a decimal number. `--` ends the options. Exactly one path is required.
- stdout is exactly one line: a JSON object followed by a newline. Diagnostics go to stderr only, and never hold file
  bytes or the path.
- The file is opened read-only, with share mode read, write and delete on Windows (it never blocks a running host), and
  by positioned reads. It is never written, no parent is followed, no other file is opened and there is no network.
  A path that is not a regular file is an `io` error.
- A panic is caught and reported as `invalid` with the message `internal error` (stderr says `vhdkit-cli: internal
  error`). An internal 60 second deadline ends the process with an `io` error, `internal deadline exceeded`, if the
  work somehow outlasts it; the work is bounded by `--max-bytes`, so this is a backstop.

### Exit codes

| Code | `error.kind` | Meaning |
|---|---|---|
| 0 | none (`"ok":true`) | inspected |
| 2 | `invalid` | any invalid, hostile, corrupt or truncated structure, an unsupported version or unknown required item, and a caught panic |
| 3 | `limit` | a cap was reached (`--max-bytes`, or a structure count over a limit) |
| 4 | `io` or `usage` | the file could not be opened or read, is not a regular file, the deadline passed, or the command line is wrong |

### Success line

`{"ok":true, ...}` with these fields, in this order:

| Field | Type | Notes |
|---|---|---|
| `ok` | `true` | |
| `disk_type` | string | `fixed`, `dynamic`, `differencing` or `undetermined`. Fixed versus dynamic is not a field of the format: `fixed` is LeaveBlockAllocated set with every scanned payload entry fully present, else `dynamic`; `undetermined` when the scan cap stopped early |
| `virtual_size` | number | bytes |
| `block_size` | number | bytes |
| `logical_sector_size` | number | bytes |
| `physical_sector_size` | number | bytes |
| `virtual_disk_id` | string | GUID text, see below |
| `data_write_guid` | string | GUID text |
| `file_write_guid` | string | GUID text |
| `log_pending` | bool | a log needs replaying. It is reported, never replayed |
| `parent_paths` | array of strings | the candidate paths, in the order [MS-VHDX] 2.6.2.6.3 gives (`relative_path`, `volume_path`, `absolute_win32_path`), whatever order the file holds them; empty when there is no parent |
| `parent_entries` | array of `{"key":string,"value":string}` | every parent locator entry in file order; empty when there is no parent |
| `parent_linkage` | string or `null` | GUID text; `null` when there is no parent |
| `parent_linkage2` | string or `null` | GUID text; `null` when absent |
| `bytes_read` | number | bytes the library asked of the file; never above `--max-bytes` |

Strings are JSON-escaped; control characters and 0x7f are written as `\u00xx`.

### Error line

    {"ok":false,"error":{"kind":"<invalid|limit|io|usage>","message":"<short text>"}}

The message names a structure or a failure (`truncated image`, `bytes read over the limit`, `a path is required`,
`cannot open the file: <OS error kind>`), never file contents.

### GUID text

A GUID is printed lowercase in the 8-4-4-4-12 form, with the first three fields read little-endian from the file (the
[MS-DTYP] 2.3.4.2 packet representation). [MS-VHDX] does not state its GUID byte order (`docs/sources.md` R7), so the
text of `virtual_disk_id`, `data_write_guid`, `file_write_guid`, `parent_linkage` and `parent_linkage2` was
confirmed against seven real images on 2026-12-03 (and nine more on 2026-12-04) (`docs/sources.md`, "Real-image check"; `ROADMAP.md`, `vhdx.guid`).

**Do not use `virtual_disk_id` or `data_write_guid` to recognise a file or to detect a loop when walking a chain
yourself.** A differencing child written by Windows (`New-VHD -Differencing`) carries the same `virtual_disk_id` and
`data_write_guid` as its parent (`docs/sources.md`, "Windows-written images"). Use `file_write_guid`, as the library's
own chain walk does, together with a depth cap.

## Example

**Real output.** From a file made by Windows (`New-VHD -Dynamic`, 4096-byte sectors) on 2026-12-04, release build:

    $ vhdkit-cli inspect dyn4k.vhdx
    {"ok":true,"disk_type":"dynamic","virtual_size":67108864,"block_size":33554432,"logical_sector_size":4096,"physical_sector_size":4096,"virtual_disk_id":"a9196367-af28-4ece-ae18-f6b4e1d00143","data_write_guid":"a9196367-af28-4ece-ae18-f6b4e1d00143","file_write_guid":"a4eee666-d82c-4ef0-954a-9d69e5e92cd8","log_pending":false,"parent_paths":[],"parent_entries":[],"parent_linkage":null,"parent_linkage2":null,"bytes_read":205376}
    $ echo $?
    0

A differencing child written by Windows (`New-VHD -Differencing`) gives `"disk_type":"differencing"` and three
`parent_paths`: the relative path (`.\dyn.vhdx`, JSON-escaped as `".\\dyn.vhdx"`), the volume path
(`\\?\Volume{guid}\...`) and the absolute path (`D:\...\dyn.vhdx`), in that order. `parent_entries` lists the five
entries in file order (`parent_linkage`, `absolute_win32_path`, `relative_path`, `volume_path`, `parent_linkage2`), and
`parent_linkage2` is the all-zero GUID, which means "no second linkage". `parent_linkage` equals the parent's
`data_write_guid`.

### What a caller must do with the parent paths

The paths are the writer's text, never opened by this tool, and they are untrusted:

- `relative_path` is relative to the **directory of the child file**, not to the caller's working directory; it uses
  `\` separators and may contain `..`. Resolve it against the child's directory and confine the result.
- `absolute_win32_path` is a plain `D:\...` path as Windows writes it (the specification says it begins with `\\?\`;
  Windows does not); `volume_path` names a volume by GUID with no drive letter and only resolves on the machine that
  wrote the file. Do not strip a prefix by length.
- On Unix a path with backslashes is one file name; convert separators deliberately.
- `parent_linkage` is the `data_write_guid` of the whole Windows-written family (a child, its parent and its
  grandparent share it), so it cannot tell a parent from a grandparent. Pin the parent by path and `file_write_guid`,
  and keep a depth cap.

## Build and test

Run from this directory:

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test

`tests/cli.rs` runs the binary as a child process over derived images and checks the contract above, including that the
file is not modified and a truncation and bit-flip sweep through the process boundary. Minimum supported Rust version
1.85.

## Platforms

Windows opens with `share_mode(7)` and reads with `seek_read`; Unix reads with `read_at` from `std::os::unix::fs`.
`cargo check --target x86_64-unknown-linux-gnu` type-checks the crate; the binary has not been run on Linux.
